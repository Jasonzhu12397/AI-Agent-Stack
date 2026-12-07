use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const SECRET: &str = "local-only-change-before-production";
const TENANT: &str = "11111111-1111-1111-1111-111111111111";
const PROJECT: &str = "22222222-2222-2222-2222-222222222222";
const SESSION: &str = "owner-session";
const OUTSIDER_SESSION: &str = "tenant-member-session";

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-chat-{}.sqlite3", uuid::Uuid::new_v4()));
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
        "CREATE TABLE core_tenant (id TEXT PRIMARY KEY, name VARCHAR(120) NOT NULL, slug VARCHAR(80) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_tenantmembership (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_project (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, name VARCHAR(120) NOT NULL, slug VARCHAR(80) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_projectmembership (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_modelprovider (id TEXT PRIMARY KEY, tenant_id TEXT, created_by_id INTEGER, name VARCHAR(120) NOT NULL, provider_type VARCHAR(32) NOT NULL, auth_mode VARCHAR(32) NOT NULL, preset_key VARCHAR(40) NOT NULL, base_url VARCHAR(500) NOT NULL, credential_ref VARCHAR(200) NOT NULL, config TEXT NOT NULL, enabled BOOLEAN NOT NULL, deployment_region VARCHAR(80) NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_modelconfig (id TEXT PRIMARY KEY, provider_id TEXT NOT NULL, display_name VARCHAR(160) NOT NULL, model_name VARCHAR(160) NOT NULL, capabilities TEXT NOT NULL, context_window INTEGER NOT NULL, max_output_tokens INTEGER NOT NULL, enabled BOOLEAN NOT NULL, fallback_model_id TEXT, version INTEGER NOT NULL)",
        "CREATE TABLE core_agentchatthread (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, created_by_id INTEGER NOT NULL, title VARCHAR(200) NOT NULL, model_config_id TEXT, archived BOOLEAN NOT NULL, execution_target VARCHAR(16) NOT NULL, external_agent_id TEXT, effort VARCHAR(16) NOT NULL, goal VARCHAR(500) NOT NULL, plan_first BOOLEAN NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_agentchatmessage (id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, role VARCHAR(16) NOT NULL, content TEXT NOT NULL, author_id INTEGER, context TEXT NOT NULL, usage TEXT NOT NULL, tool_calls TEXT NOT NULL, error_code VARCHAR(64) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_agentnode (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, name TEXT NOT NULL, node_type TEXT NOT NULL, status TEXT NOT NULL, cluster_name TEXT, agent_version TEXT, labels TEXT NOT NULL DEFAULT '{}', last_seen_at DATETIME, created_at DATETIME, updated_at DATETIME)",
        "CREATE TABLE core_agentcommand (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, node_id TEXT NOT NULL, requested_by_id INTEGER NOT NULL, command_type TEXT NOT NULL, payload TEXT NOT NULL, status TEXT NOT NULL, idempotency_key TEXT NOT NULL, plan_hash TEXT NOT NULL, approved_plan_hash TEXT NOT NULL, approved_at DATETIME, attempts INTEGER NOT NULL, max_attempts INTEGER NOT NULL, lease_token TEXT, lease_expires_at DATETIME, result TEXT, error TEXT, started_at DATETIME, finished_at DATETIME, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, UNIQUE(tenant_id, idempotency_key))",
        "CREATE TABLE core_clusterdeployment (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, eph_node_id TEXT NOT NULL, target_node_id TEXT, requested_by_id INTEGER NOT NULL, cluster_name TEXT NOT NULL, kubernetes_version TEXT NOT NULL, spec TEXT NOT NULL, plan_result TEXT NOT NULL, preflight_result TEXT NOT NULL, status TEXT NOT NULL, idempotency_key TEXT NOT NULL, error TEXT NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_infrastructurenetworkprofile (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, profile TEXT NOT NULL)",
        "CREATE TABLE core_agentchatattachment (id TEXT PRIMARY KEY, thread_id TEXT NOT NULL, uploaded_by_id INTEGER NOT NULL, filename VARCHAR(255) NOT NULL, content_type VARCHAR(128) NOT NULL, size_bytes INTEGER NOT NULL, file VARCHAR(100) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_agentplugindefinition (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, created_by_id INTEGER NOT NULL, plugin_key VARCHAR(100) NOT NULL, name VARCHAR(120) NOT NULL, description TEXT NOT NULL, version VARCHAR(40) NOT NULL, protocol VARCHAR(32) NOT NULL, endpoint_url VARCHAR(500) NOT NULL, auth_required BOOLEAN NOT NULL, credential_ref VARCHAR(2048) NOT NULL, capabilities TEXT NOT NULL, manifest TEXT NOT NULL, input_schema TEXT NOT NULL, output_schema TEXT NOT NULL, timeout_seconds INTEGER NOT NULL, max_concurrency INTEGER NOT NULL, enabled BOOLEAN NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_scheduledchatjob (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, created_by_id INTEGER NOT NULL, name VARCHAR(160) NOT NULL, prompt TEXT NOT NULL, cadence VARCHAR(16) NOT NULL, hour INTEGER NOT NULL, weekday INTEGER NOT NULL, execution_target VARCHAR(16) NOT NULL, effort VARCHAR(16) NOT NULL, status VARCHAR(16) NOT NULL, next_run_at DATETIME NOT NULL, last_run_at DATETIME, last_error_code VARCHAR(64) NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, model_config_id TEXT, thread_id TEXT, external_agent_id TEXT)",
        "CREATE TABLE core_auditevent (id TEXT PRIMARY KEY, tenant_id TEXT, project_id TEXT, actor_id INTEGER, event_type VARCHAR(120) NOT NULL, resource_type VARCHAR(80) NOT NULL, resource_id VARCHAR(64) NOT NULL, outcome VARCHAR(16) NOT NULL, request_id VARCHAR(64) NOT NULL, remote_addr TEXT, user_agent VARCHAR(256) NOT NULL, metadata TEXT NOT NULL, previous_hash VARCHAR(64) NOT NULL, event_hash VARCHAR(64) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_agentplugininstallation (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, plugin_id TEXT NOT NULL, plugin_version VARCHAR(40) NOT NULL, status VARCHAR(16) NOT NULL, granted_capabilities TEXT NOT NULL, credential_ref VARCHAR(200) NOT NULL, installed_by_id INTEGER NOT NULL, revision INTEGER NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (1, 'alice', 'alice@example.com', 0, 1)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenant (id, name, slug, created_at) VALUES (?, 'Acme', 'acme', datetime('now'))")
        .bind(TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES (?, ?, 1, 'owner', datetime('now'))")
        .bind(uuid::Uuid::new_v4().to_string()).bind(TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (2, 'bob', 'bob@example.com', 0, 1)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES (?, ?, 2, 'member', datetime('now'))")
        .bind(uuid::Uuid::new_v4().to_string()).bind(TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_project (id, tenant_id, name, slug, created_at) VALUES (?, ?, 'Console', 'console', datetime('now'))")
        .bind(PROJECT).bind(TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) VALUES (?, ?, 1, 'admin', datetime('now'))")
        .bind(uuid::Uuid::new_v4().to_string()).bind(PROJECT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_modelprovider (id, tenant_id, created_by_id, name, provider_type, auth_mode, preset_key, base_url, credential_ref, config, enabled, deployment_region, created_at, updated_at) VALUES ('provider-1', ?, 1, 'Local echo', 'fake', 'platform_pool', '', '', '', '{\"response\": \"Echo reply\"}', 1, '', datetime('now'), datetime('now'))")
        .bind(TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_modelconfig (id, provider_id, display_name, model_name, capabilities, context_window, max_output_tokens, enabled, version) VALUES ('bbbbbbbb-1111-1111-1111-111111111111', 'provider-1', 'Echo', 'demo-echo', '[\"chat\",\"tools\"]', 8192, 2048, 1, 1)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_agentnode (id, tenant_id, project_id, name, node_type, status, last_seen_at) VALUES ('node-2', ?, ?, 'local-1', 'local_runner', 'online', CURRENT_TIMESTAMP)")
        .bind(TENANT).bind(PROJECT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_agentnode (id, tenant_id, project_id, name, node_type, status, last_seen_at) VALUES ('node-1', ?, ?, 'eph-1', 'eph_node', 'online', CURRENT_TIMESTAMP)")
        .bind(TENANT).bind(PROJECT).execute(&pool).await.unwrap();
    let data = session_token_hash(SESSION);
    sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, 1, datetime('now', '+1 day'), CURRENT_TIMESTAMP)").bind(&data).execute(&pool).await.unwrap();
    let outsider = session_token_hash(OUTSIDER_SESSION);
    sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, 2, datetime('now', '+1 day'), CURRENT_TIMESTAMP)").bind(&outsider).execute(&pool).await.unwrap();
    pool.close().await;
    let config = Config::for_test("127.0.0.1:0".into(), url, Some(SECRET.to_string()));
    AppState::new(config).unwrap()
}

async fn call_as(
    state: &AppState,
    session: &str,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(
            "cookie",
            format!("sessionid={session}; csrftoken=0123456789abcdef0123456789abcdef"),
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        );
    let request = match body {
        Some(body) => request
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => request.body(Body::empty()).unwrap(),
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

async fn call(
    state: &AppState,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header(
            "cookie",
            format!("sessionid={SESSION}; csrftoken=0123456789abcdef0123456789abcdef"),
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        );
    let request = match body {
        Some(body) => request
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => request.body(Body::empty()).unwrap(),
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
async fn manages_chat_threads_in_real_storage() {
    let state = state().await;
    let collection = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-chat/threads/");
    let (status, body) = call(
        &state,
        "POST",
        &collection,
        Some(json!({"title": "  Fleet review  ", "execution_target": "local", "goal": "Check nodes"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["title"], "Fleet review");
    assert_eq!(body["execution_target"], "local");
    assert_eq!(
        body["model_config_id"],
        "bbbbbbbb-1111-1111-1111-111111111111"
    );
    let thread = body["id"].as_str().unwrap().to_string();

    let (status, body) = call(&state, "GET", &collection, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"].as_array().unwrap().len(), 1);
    assert_eq!(body["items"][0]["id"], thread);

    let detail = format!("/api/v1/agent-chat/threads/{thread}/");
    let (status, body) = call(&state, "GET", &detail, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["messages"].as_array().unwrap().len(), 0);
    assert_eq!(body["attachments"].as_array().unwrap().len(), 0);

    let (status, body) = call(
        &state,
        "PATCH",
        &detail,
        Some(json!({"title": "Renamed", "archived": true})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["title"], "Renamed");
    assert_eq!(body["archived"], true);

    let (status, _) = call(&state, "DELETE", &detail, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);

    let context = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-chat/context/");
    let (status, body) = call(&state, "GET", &context, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["project"]["id"], PROJECT);
    assert_eq!(body["models"][0]["model_name"], "demo-echo");
}

#[tokio::test]
async fn lists_thread_messages_with_usage_and_context() {
    let state = state().await;
    let (status, thread) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-chat/threads/"),
        Some(json!({"title": "History"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let thread_id = thread["id"].as_str().unwrap().to_string();
    let pool = state.identity_pool.as_ref().unwrap();
    for (id, role, content, usage) in [
        ("m1", "user", "hello", "{}"),
        (
            "m2",
            "assistant",
            "hi",
            "{\"input_tokens\": 2, \"output_tokens\": 3}",
        ),
    ] {
        sqlx::query(
            "INSERT INTO core_agentchatmessage (id, thread_id, role, content, author_id, context, \
             usage, tool_calls, error_code, created_at) VALUES (?, ?, ?, ?, 1, '{}', ?, '[]', '', \
             datetime('now'))",
        )
        .bind(id)
        .bind(&thread_id)
        .bind(role)
        .bind(content)
        .bind(usage)
        .execute(pool)
        .await
        .unwrap();
    }
    let (status, body) = call(
        &state,
        "GET",
        &format!("/api/v1/agent-chat/threads/{thread_id}/messages/"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let items = body["items"].as_array().unwrap();
    assert_eq!(items.len(), 2);
    assert_eq!(items[1]["role"], "assistant");
    assert_eq!(items[1]["usage"]["output_tokens"], 3);
    assert_eq!(items[1]["author"], "alice");
}

#[tokio::test]
async fn creates_user_and_assistant_messages_in_real_storage() {
    let state = state().await;
    let (status, thread) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-chat/threads/"),
        Some(json!({"title": "New conversation"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let thread_id = thread["id"].as_str().unwrap().to_string();
    let uri = format!("/api/v1/agent-chat/threads/{thread_id}/messages/");

    let (status, body) = call(
        &state,
        "POST",
        &uri,
        Some(json!({"content": "  first line\nsecond line  ", "context": {"skills": ["s1"]}})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["user"]["role"], "user");
    assert_eq!(body["user"]["content"], "first line\nsecond line");
    assert_eq!(body["user"]["author"], "alice");
    assert_eq!(body["assistant"]["content"], "Echo reply");
    assert_eq!(body["assistant"]["usage"]["provider"], "Local echo");
    assert_eq!(body["assistant"]["usage"]["model"], "demo-echo");

    let (status, body) = call(&state, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"].as_array().unwrap().len(), 2);
    assert_eq!(body["items"][0]["context"]["skills"][0], "s1");

    let pool = state.identity_pool.as_ref().unwrap();
    let title = sqlx::query_scalar::<_, String>(
        "SELECT title FROM core_agentchatthread WHERE CAST(id AS TEXT) = ?",
    )
    .bind(&thread_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(title, "first line");

    let (status, body) = call(&state, "POST", &uri, Some(json!({"content": "   "}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "INVALID_MESSAGE");

    let (status, _) = call(
        &state,
        "DELETE",
        &format!("/api/v1/agent-chat/threads/{thread_id}/"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let remaining = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_agentchatmessage WHERE CAST(thread_id AS TEXT) = ?",
    )
    .bind(&thread_id)
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(remaining, 0);
}

#[tokio::test]
async fn tests_model_config_against_the_provider() {
    let state = state().await;
    let uri = format!(
        "/api/v1/tenants/{TENANT}/model-configs/bbbbbbbb-1111-1111-1111-111111111111/test/"
    );
    let (status, body) = call(
        &state,
        "POST",
        &uri,
        Some(json!({"messages": [{"role": "user", "content": "ping"}]})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["content"], "Echo reply");
    assert_eq!(body["provider"], "Local echo");
    assert_eq!(body["model"], "demo-echo");

    let (status, body) = call(&state, "POST", &uri, Some(json!({"messages": []}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "INVALID_MESSAGES");

    let missing = format!("/api/v1/tenants/{TENANT}/model-configs/missing/test/");
    let (status, _) = call(&state, "POST", &missing, Some(json!({}))).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn stores_chat_attachments_in_real_storage() {
    let mut state = state().await;
    let media = std::env::temp_dir().join(format!("rust-media-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&media).unwrap();
    state.config.media_root = media.to_string_lossy().to_string();
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-chat/threads/"),
        Some(json!({"title": "Files"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let thread_id = body["id"].as_str().unwrap().to_string();
    let collection = format!("/api/v1/agent-chat/threads/{thread_id}/attachments/");

    let boundary = "X-BOUNDARY";
    let multipart = format!(
        "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"notes.txt\"\r\nContent-Type: text/plain\r\n\r\nhello attach\r\n--{boundary}--\r\n"
    );
    let request = Request::builder()
        .method("POST")
        .uri(&collection)
        .header(
            "cookie",
            format!("sessionid={SESSION}; csrftoken=0123456789abcdef0123456789abcdef"),
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        )
        .header(
            "content-type",
            format!("multipart/form-data; boundary={boundary}"),
        )
        .body(Body::from(multipart))
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::CREATED);
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["filename"], "notes.txt");
    assert_eq!(body["content_type"], "text/plain");
    assert_eq!(body["size_bytes"], 12);
    let attachment_id = body["id"].as_str().unwrap().to_string();

    let (status, body) = call(&state, "GET", &collection, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"].as_array().unwrap().len(), 1);

    let request = Request::builder()
        .method("GET")
        .uri(format!("/api/v1/agent-chat/attachments/{attachment_id}/"))
        .header("cookie", format!("sessionid={SESSION}"))
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    assert_eq!(&bytes[..], b"hello attach");

    let (status, _) = call(
        &state,
        "DELETE",
        &format!("/api/v1/agent-chat/attachments/{attachment_id}/"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, _) = call(&state, "GET", &collection, None).await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn manages_scheduled_chat_jobs() {
    let state = state().await;
    let base = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/scheduled-jobs/");
    let (status, body) = call(
        &state,
        "POST",
        &base,
        Some(json!({
            "name": "Morning fleet check",
            "prompt": "Check nodes",
            "cadence": "weekly",
            "hour": 8,
            "weekday": 2,
            "model_config_id": "bbbbbbbb-1111-1111-1111-111111111111"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], "Morning fleet check");
    assert_eq!(body["status"], "active");
    assert_eq!(body["enabled"], true);
    assert_eq!(body["weekday"], 2);
    assert_eq!(
        body["model_config_id"],
        "bbbbbbbb-1111-1111-1111-111111111111"
    );
    let id = body["id"].as_str().unwrap().to_string();

    let (status, body) = call(&state, "GET", &base, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"].as_array().unwrap().len(), 1);

    let item = format!("{base}{id}/");
    let (status, body) = call(
        &state,
        "PATCH",
        &item,
        Some(json!({"enabled": false, "hour": 9})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "paused");
    assert_eq!(body["enabled"], false);
    assert_eq!(body["hour"], 9);

    let (status, body) = call(
        &state,
        "POST",
        &base,
        Some(json!({"name": "", "prompt": "x"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["code"], "INVALID_SCHEDULED_JOB");

    let (status, _) = call(&state, "DELETE", &item, None).await;
    assert_eq!(status, StatusCode::NO_CONTENT);
    let (status, body) = call(&state, "GET", &base, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["items"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn runs_scheduled_job_now() {
    let state = state().await;
    let base = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/scheduled-jobs/");
    let (status, body) = call(
        &state,
        "POST",
        &base,
        Some(json!({
            "name": "Fleet digest",
            "prompt": "Summarize the fleet",
            "cadence": "daily",
            "model_config_id": "bbbbbbbb-1111-1111-1111-111111111111"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let id = body["id"].as_str().unwrap().to_string();
    let (status, body) = call(&state, "POST", &format!("{base}{id}/run-now/"), None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["error_code"], "");
    assert!(body["thread_id"].is_string());
    assert!(!body["assistant_message_id"].as_str().unwrap().is_empty());
    let (status, body) = call(&state, "GET", &base, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["items"][0]["last_run_at"].is_string());
    assert!(body["items"][0]["thread_id"].is_string());
}

#[tokio::test]
async fn dispatches_due_scheduled_jobs_once() {
    let state = state().await;
    let pool = state.identity_pool.clone().expect("identity pool");
    sqlx::query(
        "INSERT INTO core_scheduledchatjob (id, tenant_id, project_id, created_by_id, name, prompt, \
         cadence, hour, weekday, execution_target, effort, status, next_run_at, last_error_code, \
         created_at, updated_at, model_config_id) VALUES \
         ('due-job', ?, ?, 1, 'Due digest', 'Summarize the fleet', 'daily', 0, 0, 'cloud', 'auto', \
         'active', datetime('now', '-5 minutes'), '', datetime('now'), datetime('now'), \
         'bbbbbbbb-1111-1111-1111-111111111111')",
    )
    .bind(TENANT)
    .bind(PROJECT)
    .execute(&pool)
    .await
    .unwrap();
    let ran = ai_agent_stack_api::scheduled_api::dispatch_due_jobs(&state, 3)
        .await
        .unwrap();
    assert_eq!(ran, 1);
    let (thread_id, last_error): (Option<String>, String) = sqlx::query_as(
        "SELECT CAST(thread_id AS TEXT), last_error_code FROM core_scheduledchatjob WHERE id = 'due-job'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(thread_id.is_some());
    assert_eq!(last_error, "");
    let messages: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_agentchatmessage WHERE CAST(thread_id AS TEXT) = ?",
    )
    .bind(thread_id.unwrap())
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(messages, 2);
    let due: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_scheduledchatjob WHERE id = 'due-job' AND next_run_at <= datetime('now')",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(due, 0);
    let second = ai_agent_stack_api::scheduled_api::dispatch_due_jobs(&state, 3)
        .await
        .unwrap();
    assert_eq!(second, 0);
}

#[tokio::test]
async fn rejects_tools_when_the_model_lacks_the_capability() {
    let state = state().await;
    let (status, thread) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-chat/threads/"),
        Some(json!({"title": "No tools"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let thread_id = thread["id"].as_str().unwrap().to_string();
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query("UPDATE core_modelconfig SET capabilities = ?")
        .bind(r#"["chat"]"#)
        .execute(pool)
        .await
        .unwrap();
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-chat/threads/{thread_id}/messages/"),
        Some(json!({"content": "hello"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["error"]["code"], "MODEL_CAPABILITY_MISSING");
}

#[tokio::test]
async fn rejects_tool_calls_with_unknown_arguments() {
    let state = state().await;
    let (status, thread) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-chat/threads/"),
        Some(json!({"title": "Bad tool args"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let thread_id = thread["id"].as_str().unwrap().to_string();
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query("UPDATE core_modelprovider SET config = ? WHERE id = 'provider-1'")
        .bind(r#"{"response":"Tool answer","tool_calls":[{"id":"call-1","type":"function","function":{"name":"stack_list_nodes","arguments":"{\"bogus\":1}"}}]}"#)
        .execute(pool)
        .await
        .unwrap();
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-chat/threads/{thread_id}/messages/"),
        Some(json!({"content": "list nodes"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_GATEWAY, "{body}");
    assert_eq!(body["error"]["code"], "MODEL_TOOL_CALL_INVALID");
}

#[tokio::test]
async fn executes_platform_tools_selected_by_the_model() {
    let state = state().await;
    let (status, thread) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-chat/threads/"),
        Some(json!({"title": "Tools"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let thread_id = thread["id"].as_str().unwrap().to_string();
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query(
        "UPDATE core_modelprovider SET config = ? WHERE id = 'provider-1'",
    )
    .bind(r#"{"response":"Tool answer","final_response":"Tool answer","tool_calls":[{"id":"call-1","type":"function","function":{"name":"stack_list_nodes","arguments":"{}"}}]}"#)
    .execute(pool)
    .await
    .unwrap();
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-chat/threads/{thread_id}/messages/"),
        Some(json!({"content": "list nodes"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["assistant"]["content"], "Tool answer");
    assert_eq!(
        body["assistant"]["tool_calls"][0]["name"],
        "stack_list_nodes"
    );
    assert_eq!(body["assistant"]["tool_calls"][0]["ok"], true);
    assert_eq!(body["assistant"]["usage"]["tool_calls"], 1);
}

#[tokio::test]
async fn tenant_member_cannot_read_another_projects_chat() {
    let state = state().await;
    let collection = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-chat/threads/");
    let (status, body) = call(
        &state,
        "POST",
        &collection,
        Some(json!({"title": "Owner only"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let thread = body["id"].as_str().unwrap().to_string();
    let detail = format!("/api/v1/agent-chat/threads/{thread}/");
    let messages = format!("/api/v1/agent-chat/threads/{thread}/messages/");
    let attachments = format!("/api/v1/agent-chat/threads/{thread}/attachments/");
    let attachment_id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO core_agentchatattachment (id, thread_id, uploaded_by_id, filename, content_type, size_bytes, file, created_at) VALUES (?, ?, 1, 'private.txt', 'text/plain', 7, 'private.txt', datetime('now'))",
    )
    .bind(&attachment_id)
    .bind(&thread)
    .execute(state.identity_pool.as_ref().unwrap())
    .await
    .unwrap();
    let attachment = format!("/api/v1/agent-chat/attachments/{attachment_id}/");

    for (method, uri, payload) in [
        ("GET", detail.as_str(), None),
        ("PATCH", detail.as_str(), Some(json!({"title": "Hijacked"}))),
        ("DELETE", detail.as_str(), None),
        ("GET", messages.as_str(), None),
        (
            "POST",
            messages.as_str(),
            Some(json!({"content": "Hijacked"})),
        ),
        ("GET", attachments.as_str(), None),
        ("POST", attachments.as_str(), Some(json!({}))),
        ("GET", attachment.as_str(), None),
        ("DELETE", attachment.as_str(), None),
    ] {
        let (status, body) = call_as(&state, OUTSIDER_SESSION, method, uri, payload).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {uri}: {body}");
    }

    let (status, body) = call(&state, "GET", &detail, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["title"], "Owner only");
}

#[tokio::test]
async fn project_viewers_cannot_create_threads_or_messages() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query(
        "INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) \
         VALUES (?, ?, 2, 'viewer', datetime('now'))",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();

    let collection = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-chat/threads/");
    let (status, body) = call_as(
        &state,
        OUTSIDER_SESSION,
        "POST",
        &collection,
        Some(json!({"title": "Viewer thread"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = call_as(
        &state,
        SESSION,
        "POST",
        &collection,
        Some(json!({"title": "Owner thread"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let thread = body["id"].as_str().unwrap();
    let messages = format!("/api/v1/agent-chat/threads/{thread}/messages/");
    let (status, body) = call_as(
        &state,
        OUTSIDER_SESSION,
        "POST",
        &messages,
        Some(json!({"content": "viewer should not send"})),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND, "{body}");
}

#[tokio::test]
async fn project_viewers_cannot_mutate_scheduled_jobs() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query(
        "INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) \
         VALUES (?, ?, 2, 'viewer', datetime('now'))",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(PROJECT)
    .execute(pool)
    .await
    .unwrap();

    let collection = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/scheduled-jobs/");
    let (status, body) = call_as(
        &state,
        OUTSIDER_SESSION,
        "POST",
        &collection,
        Some(json!({"name": "Viewer job", "prompt": "should not exist"})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");

    let (status, body) = call_as(
        &state,
        SESSION,
        "POST",
        &collection,
        Some(json!({"name": "Owner job", "prompt": "run the report"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let job = body["id"].as_str().unwrap();
    let detail = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/scheduled-jobs/{job}/");
    let (status, body) = call_as(&state, OUTSIDER_SESSION, "DELETE", &detail, None).await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}

#[tokio::test]
async fn falls_back_to_the_configured_model_when_the_primary_fails() {
    let state = state().await;
    {
        let pool = state.identity_pool.as_ref().unwrap();
        sqlx::query(
            "INSERT INTO core_modelconfig (id, provider_id, display_name, model_name, capabilities, context_window, max_output_tokens, enabled, version, fallback_model_id) \
             VALUES ('cccccccc-1111-1111-1111-111111111111', 'provider-1', 'Fallback', 'demo-fallback', '[\"chat\",\"tools\"]', 8192, 2048, 1, 1, NULL)",
        )
        .execute(pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE core_modelconfig SET context_window = 1, max_output_tokens = 1, fallback_model_id = 'cccccccc-1111-1111-1111-111111111111' WHERE id = 'bbbbbbbb-1111-1111-1111-111111111111'",
        )
        .execute(pool)
        .await
        .unwrap();
    }
    let (status, thread) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-chat/threads/"),
        Some(
            json!({"title": "Fallback", "model_config_id": "bbbbbbbb-1111-1111-1111-111111111111"}),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{thread}");
    let thread_id = thread["id"].as_str().unwrap();
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-chat/threads/{thread_id}/messages/"),
        Some(json!({"content": "hello"})),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["assistant"]["content"], "Echo reply");
    assert_eq!(body["assistant"]["usage"]["model"], "demo-fallback");
    assert_eq!(
        body["assistant"]["usage"]["fallback_attempts"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
}
