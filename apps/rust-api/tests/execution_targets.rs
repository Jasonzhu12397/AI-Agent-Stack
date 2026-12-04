use ai_agent_stack_api::chat_tools;
use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const SECRET: &str = "local-only-change-before-production";
const SESSION: &str = "exec-target-session";
const TENANT: &str = "tenant-exec";
const PROJECT: &str = "project-exec";
const BASE: &str = "/api/v1/tenants/tenant-exec/projects/project-exec/";

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-exec-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    let config = Config::for_test("127.0.0.1:0".into(), url, Some(SECRET.to_string()));
    let state = AppState::new(config).unwrap();
    state.migrate_identity().await.unwrap();
    let pool = state.identity_pool.clone().expect("pool");
    sqlx::query(
        "INSERT INTO platform_users (id, username, email, is_staff, is_active) \
         VALUES (1, 'exec', 'exec@example.com', 0, 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenant (id, name, slug, created_at) \
         VALUES (?, 'Exec', 'exec', CURRENT_TIMESTAMP)",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_project (id, name, slug, created_at, tenant_id) \
         VALUES (?, 'Exec project', 'exec-project', CURRENT_TIMESTAMP, ?)",
    )
    .bind(PROJECT)
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES ('membership-exec', ?, 1, 'owner', CURRENT_TIMESTAMP)",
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

async fn enroll_node(state: &AppState, name: &str, node_type: &str) {
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query(
        "INSERT INTO core_agentnode (id, name, node_type, cluster_name, agent_version, capabilities, \
         labels, credential_hash, status, last_seen_at, created_at, updated_at, created_by_id, \
         project_id, tenant_id, client_certificate_fingerprint) \
         VALUES (?, ?, ?, '', '0.1.0', '{}', '{}', 'hash', 'online', CURRENT_TIMESTAMP, \
         CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, 1, ?, ?, '')",
    )
    .bind(format!("node-{name}"))
    .bind(name)
    .bind(node_type)
    .bind(PROJECT)
    .bind(TENANT)
    .execute(pool)
    .await
    .unwrap();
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

#[tokio::test]
async fn the_five_boundaries_are_listed_with_live_availability() {
    let state = state().await;
    let (status, body) = call(&state, "GET", &format!("{BASE}execution-targets/"), None).await;
    assert_eq!(status, StatusCode::OK);
    let keys: Vec<String> = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .map(|item| item["key"].as_str().unwrap().to_string())
        .collect();
    assert_eq!(keys, vec!["external_ai", "cloud", "eph", "target", "local"]);
    let available = |key: &str| {
        body["results"]
            .as_array()
            .unwrap()
            .iter()
            .find(|item| item["key"] == key)
            .unwrap()["available"]
            .as_bool()
            .unwrap()
    };
    assert!(available("cloud"));
    assert!(!available("eph"));
    assert!(!available("target"));
    assert!(!available("local"));
}

#[tokio::test]
async fn an_offline_environment_cannot_be_selected_or_persisted() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        &format!("{BASE}agent-chat/threads/"),
        Some(json!({"title": "Target work", "execution_target": "target"})),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(body["error"]["code"], "EXECUTION_TARGET_UNAVAILABLE");

    let (status, body) = call(
        &state,
        "POST",
        &format!("{BASE}agent-chat/threads/"),
        Some(json!({"title": "Bogus", "execution_target": "cloud_control"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "INVALID_EXECUTION_TARGET");
}

#[tokio::test]
async fn a_selected_boundary_survives_a_reload() {
    let state = state().await;
    enroll_node(&state, "target-a", "target_cluster").await;
    let (status, created) = call(
        &state,
        "POST",
        &format!("{BASE}agent-chat/threads/"),
        Some(json!({"title": "Cluster ops", "execution_target": "target"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{created}");
    assert_eq!(created["execution_target"], "target");

    let id = created["id"].as_str().unwrap().to_string();
    let (status, loaded) = call(
        &state,
        "GET",
        &format!("/api/v1/agent-chat/threads/{id}/"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(loaded["execution_target"], "target");
}

#[tokio::test]
async fn tools_are_refused_outside_the_selected_boundary() {
    assert!(chat_tools::definitions_for("external_ai").is_empty());
    assert!(chat_tools::definitions_for("local").iter().all(|item| {
        let name = item["function"]["name"].as_str().unwrap();
        name.starts_with("local_")
            || matches!(
                name,
                "stack_read_shared_vault" | "stack_search_shared_vault" | "stack_create_vault_note"
            )
    }));

    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    let refused = chat_tools::execute(
        &chat_tools::ToolScope {
            state: None,
            pool,
            postgres: false,
            tenant_id: TENANT,
            project_id: PROJECT,
            thread_id: "thread",
            user_id: 1,
            execution_target: "local",
        },
        "stack_create_command",
        &json!({"node_id": "node-1", "command_type": "noop"}),
    )
    .await;
    let (code, _) = refused.expect_err("a cloud tool must not run under the local boundary");
    assert_eq!(code, "TOOL_NOT_ALLOWED_FOR_TARGET");
}
