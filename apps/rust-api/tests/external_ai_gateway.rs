use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const SECRET: &str = "local-only-change-before-production";
const SESSION: &str = "external-gateway-session";
const TENANT: &str = "tenant-gw";
const PROJECT: &str = "project-gw";
const BASE: &str = "/api/v1/tenants/tenant-gw/projects/project-gw/";

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-gw-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    let config = Config::for_test("127.0.0.1:0".into(), url, Some(SECRET.to_string()));
    let state = AppState::new(config).unwrap();
    state.migrate_identity().await.unwrap();
    let pool = state.identity_pool.clone().expect("pool");
    sqlx::query(
        "INSERT INTO platform_users (id, username, email, is_staff, is_active) \
         VALUES (1, 'gw', 'gw@example.com', 0, 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenant (id, name, slug, created_at) VALUES (?, 'GW', 'gw', CURRENT_TIMESTAMP)",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_project (id, name, slug, created_at, tenant_id) \
         VALUES (?, 'GW project', 'gw-project', CURRENT_TIMESTAMP, ?)",
    )
    .bind(PROJECT)
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES ('membership-gw', ?, 1, 'owner', CURRENT_TIMESTAMP)",
    )
    .bind(TENANT)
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

async fn call(
    state: &AppState,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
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
        .header("content-type", "application/json");
    let request = match body {
        Some(body) => builder.body(Body::from(body.to_string())).unwrap(),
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

async fn register_agent(state: &AppState, url: &str) {
    register_named_agent(state, "Remote", url).await;
}

async fn register_named_agent(state: &AppState, name: &str, url: &str) {
    let (status, body) = call(
        state,
        "POST",
        &format!("{BASE}external-agents/"),
        Some(json!({"name": name, "base_url": url, "protocol": "rest", "auth_type": "none"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    // The gateway only delegates to agents whose connectivity test passed.
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query("UPDATE core_externalagent SET last_status = 'online' WHERE name = ?")
        .bind(name)
        .execute(pool)
        .await
        .unwrap();
}

#[tokio::test]
async fn an_unsafe_target_stops_the_turn_before_any_call() {
    let state = state().await;
    register_agent(&state, "https://example.com/").await;
    let (status, thread) = call(
        &state,
        "POST",
        &format!("{BASE}agent-chat/threads/"),
        Some(json!({"title": "Delegate", "execution_target": "external_ai"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{thread}");
    let id = thread["id"].as_str().unwrap().to_string();
    let (status, reply) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-chat/threads/{id}/messages/"),
        Some(json!({"content": "Summarise the fleet"})),
    )
    .await;
    // The turn itself is stored; the failure is visible as an error message
    // rather than a successful-looking empty answer.
    assert_eq!(status, StatusCode::CREATED, "{reply}");
    assert_eq!(reply["assistant"]["error_code"], "EXTERNAL_AGENT_STATUS");
    assert!(reply["assistant"]["content"]
        .as_str()
        .unwrap()
        .contains("delegation failed"));

    let (status, tasks) = call(&state, "GET", &format!("{BASE}external-agent-tasks/"), None).await;
    assert_eq!(status, StatusCode::OK);
    // The failed delegation is recorded with its error, not shown as success.
    assert_eq!(tasks["results"][0]["status"], "failed");
}

#[tokio::test]
async fn callbacks_settle_once_and_reject_a_replayed_token() {
    let state = state().await;
    register_agent(&state, "https://93.184.216.34/").await;
    let pool = state.identity_pool.as_ref().unwrap();
    let agent_id: String = sqlx::query_scalar(
        "SELECT CAST(id AS TEXT) FROM core_externalagent WHERE project_id = ? LIMIT 1",
    )
    .bind(PROJECT)
    .fetch_one(pool)
    .await
    .unwrap();
    let task_id = "task-callback-1";
    let token = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
    sqlx::query(
        "INSERT INTO core_externalagenttask \
         (id, tenant_id, project_id, agent_id, thread_id, status, prompt, request, response, error, \
          callback_token_hash, idempotency_key, deadline_at, created_at, updated_at, completed_at) \
         VALUES (?, ?, ?, ?, NULL, 'running', 'do it', '{}', '', '', ?, 'idem-1', \
         datetime('now', '+5 minutes'), CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, NULL)",
    )
    .bind(task_id)
    .bind(TENANT)
    .bind(PROJECT)
    .bind(&agent_id)
    .bind(format!("{:x}", Sha256::digest(token.as_bytes())))
    .execute(pool)
    .await
    .unwrap();

    let uri = format!("/api/v1/external-agents/callbacks/{task_id}/{token}/");
    let (status, body) = call(
        &state,
        "POST",
        &uri,
        Some(json!({"status": "succeeded", "output": "Fleet looks healthy"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["acknowledged"], true);

    let (status, body) = call(
        &state,
        "POST",
        &uri,
        Some(json!({"status": "succeeded", "output": "second delivery"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "EXTERNAL_TASK_ALREADY_SETTLED");

    let (status, body) = call(
        &state,
        "POST",
        &format!(
            "/api/v1/external-agents/callbacks/{task_id}/{}/",
            "0".repeat(64)
        ),
        Some(json!({"status": "succeeded", "output": "spoofed"})),
    )
    .await;
    assert_eq!(status, StatusCode::UNAUTHORIZED, "{body}");
    assert_eq!(body["error"]["code"], "EXTERNAL_CALLBACK_TOKEN_INVALID");
}

#[tokio::test]
async fn overdue_delegations_are_swept_to_timed_out() {
    let state = state().await;
    register_agent(&state, "https://93.184.216.34/").await;
    let pool = state.identity_pool.as_ref().unwrap();
    let agent_id: String = sqlx::query_scalar(
        "SELECT CAST(id AS TEXT) FROM core_externalagent WHERE project_id = ? LIMIT 1",
    )
    .bind(PROJECT)
    .fetch_one(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_externalagenttask \
         (id, tenant_id, project_id, agent_id, thread_id, status, prompt, request, response, error, \
          callback_token_hash, idempotency_key, deadline_at, created_at, updated_at, completed_at) \
         VALUES ('task-late', ?, ?, ?, NULL, 'queued', 'slow', '{}', '', '', 'hash', 'idem-2', \
         datetime('now', '-5 minutes'), CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, NULL)",
    )
    .bind(TENANT)
    .bind(PROJECT)
    .bind(&agent_id)
    .execute(pool)
    .await
    .unwrap();

    let (status, body) = call(&state, "GET", &format!("{BASE}external-agent-tasks/"), None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["results"][0]["status"], "timed_out");
}

#[tokio::test]
async fn a_scheduled_job_pins_the_agent_it_names() {
    let state = state().await;
    register_named_agent(&state, "Nightly", "https://example.com/").await;
    let pool = state.identity_pool.as_ref().unwrap();
    let agent: String = sqlx::query_scalar(
        "SELECT CAST(id AS TEXT) FROM core_externalagent WHERE name = 'Nightly'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    let (status, body) = call(
        &state,
        "POST",
        &format!("{BASE}scheduled-jobs/"),
        Some(json!({
            "name": "Nightly fleet check",
            "prompt": "Check the fleet",
            "cadence": "daily",
            "execution_target": "external_ai",
            "external_agent_id": agent,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["external_agent_id"], agent);
    let stored: String = sqlx::query_scalar(
        "SELECT CAST(external_agent_id AS TEXT) FROM core_scheduledchatjob WHERE CAST(id AS TEXT) = ?",
    )
    .bind(body["id"].as_str().unwrap())
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(stored, agent);

    let (status, body) = call(
        &state,
        "POST",
        &format!("{BASE}scheduled-jobs/"),
        Some(json!({
            "name": "Bad nightly job",
            "prompt": "Check the fleet",
            "cadence": "daily",
            "execution_target": "external_ai",
            "external_agent_id": "missing-agent",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn a_thread_delegates_to_the_agent_it_names() {
    let state = state().await;
    register_named_agent(&state, "First", "https://example.com/").await;
    register_named_agent(&state, "Second", "https://example.com/").await;
    let pool = state.identity_pool.as_ref().unwrap();
    let second: String =
        sqlx::query_scalar("SELECT CAST(id AS TEXT) FROM core_externalagent WHERE name = 'Second'")
            .fetch_one(pool)
            .await
            .unwrap();

    let (status, thread) = call(
        &state,
        "POST",
        &format!("{BASE}agent-chat/threads/"),
        Some(
            json!({"title": "Named agent", "execution_target": "external_ai",
                    "external_agent_id": second}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{thread}");
    assert_eq!(thread["external_agent_id"], second);
    let id = thread["id"].as_str().unwrap().to_string();

    let (status, reply) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-chat/threads/{id}/messages/"),
        Some(json!({"content": "Check the fleet"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{reply}");

    let task: (String, String) = sqlx::query_as(
        "SELECT CAST(agent_id AS TEXT), CAST(id AS TEXT) FROM core_externalagenttask WHERE thread_id = ?",
    )
    .bind(&id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(task.0, second, "the delegation must use the named agent");
    assert_eq!(
        reply["assistant"]["usage"]["execution_target"],
        "external_ai"
    );
    assert_eq!(
        reply["assistant"]["usage"]["external_task_id"],
        task.1.as_str()
    );
    assert_eq!(reply["assistant"]["usage"]["external_status"], "failed");
    assert_eq!(reply["assistant"]["usage"]["external_agent"], "Second");
    assert_eq!(
        sqlx::query_scalar::<_, String>(
            "SELECT status FROM core_externalagenttask WHERE thread_id = ?",
        )
        .bind(&id)
        .fetch_one(pool)
        .await
        .unwrap(),
        "failed"
    );

    let (status, body) = call(
        &state,
        "POST",
        &format!("{BASE}agent-chat/threads/"),
        Some(
            json!({"title": "Bad agent", "execution_target": "external_ai",
                    "external_agent_id": "not-a-registered-agent"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "EXTERNAL_AGENT_NOT_FOUND");
}
