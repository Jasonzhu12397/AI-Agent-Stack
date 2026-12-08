//! End-to-end write smoke on the PostgreSQL schema the platform ships with.
//!
//! The SQLite test suite cannot see the PostgreSQL branches of every query, so
//! this test drives real HTTP handlers against a schema produced by the actual
//! migrations: session lookup, tenant role resolution, task insert, audit chain
//! append and task re-read.

use ai_agent_stack_api::chat_tools;
use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::json;
use sqlx::{AnyPool, Row};
use tower::ServiceExt;

const SESSION: &str = "pg-writer-session";
const TENANT: &str = "tenant-pg-writer";
const PROJECT: &str = "project-pg-writer";
const PROVIDER: &str = "8d9c2f1e-3a4b-4c5d-8e9f-0a1b2c3d4e5f";
const MODEL_CONFIG: &str = "5b6c7d8e-9f0a-4b1c-8d2e-3f4a5b6c7d8e";
const EMBED_MODEL: &str = "c1d2e3f4-a5b6-4c7d-8e9f-0a1b2c3d4e5f";
const AGENT_SLUG: &str = "pg-writer-agent";

fn database_url() -> Option<String> {
    let url = std::env::var("DATABASE_URL").ok()?;
    if !url.starts_with("postgres") {
        return None;
    }
    Some(url)
}

async fn scoped_schema(url: &str) -> (AnyPool, String, String) {
    sqlx::any::install_default_drivers();
    let schema = format!("write_smoke_{}", uuid::Uuid::new_v4().simple());
    let admin = AnyPool::connect(url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    let separator = if url.contains('?') { '&' } else { '?' };
    let scoped = format!("{url}{separator}options=-c%20search_path%3D{schema}");
    (AnyPool::connect(&scoped).await.unwrap(), scoped, schema)
}

async fn drop_schema(url: &str, schema: &str) {
    let admin = AnyPool::connect(url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}

async fn seed(pool: &AnyPool) {
    sqlx::query(
        "INSERT INTO platform_users (username, email, is_active, is_staff, is_superuser) \
         VALUES ('pg-writer', 'pg-writer@example.com', TRUE, FALSE, FALSE)",
    )
    .execute(pool)
    .await
    .unwrap();
    let user_id: i64 =
        sqlx::query_scalar("SELECT id FROM platform_users WHERE username = 'pg-writer'")
            .fetch_one(pool)
            .await
            .unwrap();
    sqlx::query(
        "INSERT INTO rust_sessions (token_hash, user_id, expires_at) \
         VALUES (?, ?, NOW() + INTERVAL '1 day')",
    )
    .bind(session_token_hash(SESSION))
    .bind(user_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenant (id, name, slug, created_at) \
         VALUES (?, 'Pg Writer', 'pg-writer', NOW())",
    )
    .bind(TENANT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_project (id, tenant_id, name, slug, created_at) \
         VALUES (?, ?, 'Pg Writer', 'pg-writer', NOW())",
    )
    .bind(PROJECT)
    .bind(TENANT)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES ('pg-tenant-membership', ?, ?, 'owner', NOW())",
    )
    .bind(TENANT)
    .bind(user_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) \
         VALUES ('pg-project-membership', ?, ?, 'admin', NOW())",
    )
    .bind(PROJECT)
    .bind(user_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_modelprovider (id, tenant_id, created_by_id, name, provider_type, \
         auth_mode, preset_key, base_url, credential_ref, config, enabled, deployment_region, \
         created_at, updated_at) \
         VALUES (?, ?, ?, 'Smoke provider', 'fake', 'api_key', 'smoke', \
         'http://127.0.0.1:9', '', '{}', TRUE, '', NOW(), NOW())",
    )
    .bind(PROVIDER)
    .bind(TENANT)
    .bind(user_id)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_modelconfig (id, provider_id, model_name, display_name, capabilities, \
         context_window, max_output_tokens, input_cost_per_million, output_cost_per_million, \
         version, enabled, fallback_model_id, created_at) \
         VALUES (?, ?, 'smoke-model', 'Smoke model', '[\"chat\",\"tools\"]', 32768, 8192, 0, 0, 1, TRUE, NULL, NOW())",
    )
    .bind(MODEL_CONFIG)
    .bind(PROVIDER)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_modelconfig (id, provider_id, model_name, display_name, capabilities, \
         context_window, max_output_tokens, input_cost_per_million, output_cost_per_million, \
         version, enabled, fallback_model_id, created_at) \
         VALUES (?, ?, 'smoke-embed', 'Smoke embed', '[\"embeddings\"]', 8192, 1024, 0, 0, 1, TRUE, NULL, NOW())",
    )
    .bind(EMBED_MODEL)
    .bind(PROVIDER)
    .execute(pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_agentplugindefinition (id, plugin_key, name, description, version, \
         protocol, endpoint_url, credential_ref, auth_required, capabilities, input_schema, \
         output_schema, manifest, timeout_seconds, max_concurrency, enabled, created_at, updated_at, \
         created_by_id, tenant_id) \
         VALUES ('pg-writer-plugin-def', 'pg-writer-plugin', 'PG Writer Plugin', 'Smoke plugin', \
         '1.0.0', 'http', 'http://127.0.0.1:9/plugin', '', FALSE, '[\"chat\"]', '{}', '{}', '{}', 30, 4, \
         TRUE, NOW(), NOW(), ?, ?)",
    )
    .bind(user_id)
    .bind(TENANT)
    .execute(pool)
    .await
    .unwrap();
}

async fn post_task(state: &AppState, key: &str) -> (StatusCode, serde_json::Value) {
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri(format!(
                    "/api/v1/tenants/{TENANT}/projects/{PROJECT}/tasks/"
                ))
                .header("x-session-token", SESSION)
                .header("idempotency-key", key)
                .header("content-type", "application/json")
                .body(Body::from(
                    json!({"task_type": "demo.echo", "payload": {"message": "hello"}}).to_string(),
                ))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(json!(null)),
    )
}

#[tokio::test]
async fn creates_an_agent_run_and_chat_thread_through_http_on_postgres() {
    let Some(url) = database_url() else {
        return;
    };
    init_tracing();
    let (pool, scoped, schema) = scoped_schema(&url).await;
    let state = AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        scoped,
        Some("postgres-write-smoke".into()),
    ))
    .unwrap();
    state.migrate_identity().await.unwrap();
    seed(&pool).await;

    let (status, agent) = send(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agents/"),
        Some(json!({
            "name": "PG Writer Agent",
            "slug": AGENT_SLUG,
            "description": "Postgres write smoke agent",
            "draft_config": {
                "model_config_id": MODEL_CONFIG,
                "system_prompt": "Answer briefly.",
            },
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{agent}");
    let agent_id = agent["id"].as_str().unwrap().to_string();

    let (status, version) = send(
        &state,
        "POST",
        &format!("/api/v1/agents/{agent_id}/publish/"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{version}");
    assert_eq!(version["version"], 1);

    let (status, run) = send(
        &state,
        "POST",
        &format!("/api/v1/agents/{agent_id}/runs/"),
        Some(json!({"input": "hello from the smoke test"})),
        Some("pg-agent-run-key-1"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{run}");
    let run_id = run["id"].as_str().unwrap().to_string();

    let (status, replay) = send(
        &state,
        "POST",
        &format!("/api/v1/agents/{agent_id}/runs/"),
        Some(json!({"input": "hello from the smoke test"})),
        Some("pg-agent-run-key-1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["id"], run_id);

    let runs: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM core_agentrun")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(runs, 1, "the replay must not create a second run");

    let (status, thread) = send(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-chat/threads/"),
        Some(json!({"title": "Smoke thread"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{thread}");
    let thread_id = thread["id"].as_str().unwrap().to_string();

    let (status, message) = send(
        &state,
        "POST",
        &format!("/api/v1/agent-chat/threads/{thread_id}/messages/"),
        Some(json!({"content": "hello from the smoke thread"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{message}");

    let messages: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM core_agentchatmessage")
        .fetch_one(&pool)
        .await
        .unwrap();
    let users: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM core_agentchatmessage WHERE role = 'user'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let assistants: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM core_agentchatmessage WHERE role = 'assistant'")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!((messages, users, assistants), (2, 1, 1));

    let (status, run_detail) = send(
        &state,
        "GET",
        &format!("/api/v1/runs/{run_id}/"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{run_detail}");
    assert_eq!(run_detail["id"], run_id);

    let (status, run_list) = send(
        &state,
        "GET",
        &format!("/api/v1/agents/{agent_id}/runs/"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{run_list}");

    let (status, renamed) = send(
        &state,
        "PATCH",
        &format!("/api/v1/agent-chat/threads/{thread_id}/"),
        Some(json!({"title": "Smoke thread renamed", "archived": true})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{renamed}");
    assert_eq!(renamed["title"], "Smoke thread renamed");
    assert_eq!(renamed["archived"], true);

    let (status, installation) = send(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-plugin-installations/"),
        Some(json!({"plugin_key": "pg-writer-plugin", "granted_capabilities": ["chat"]})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{installation}");
    let installation_id = installation["id"].as_str().unwrap().to_string();

    let (status, updated) = send(
        &state,
        "POST",
        &format!("/api/v1/agent-plugin-installations/{installation_id}/status/"),
        Some(json!({"status": "disabled"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{updated}");

    let installations: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM core_agentplugininstallation")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(installations, 1);

    let (status, workflow) = send(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/workflows/"),
        Some(json!({
            "name": "Smoke flow",
            "slug": "smoke-flow",
            "draft_definition": {
                "nodes": [
                    {"id": "start", "type": "start", "config": {}},
                    {"id": "end", "type": "end", "config": {"source_node": "start"}},
                ],
                "edges": [{"source": "start", "target": "end"}],
            },
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{workflow}");
    let workflow_id = workflow["id"].as_str().unwrap().to_string();

    let (status, validation) = send(
        &state,
        "POST",
        &format!("/api/v1/workflows/{workflow_id}/validate/"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{validation}");
    assert_eq!(validation["is_valid"], true);

    let (status, published) = send(
        &state,
        "POST",
        &format!("/api/v1/workflows/{workflow_id}/publish/"),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{published}");
    assert_eq!(published["version"], 1);

    let (status, flow_run) = send(
        &state,
        "POST",
        &format!("/api/v1/workflows/{workflow_id}/runs/"),
        Some(json!({"input": {"topic": "smoke"}, "deadline_seconds": 600})),
        Some("pg-workflow-run-key-1"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{flow_run}");
    let flow_run_id = flow_run["id"].as_str().unwrap().to_string();

    let (status, replay_flow) = send(
        &state,
        "POST",
        &format!("/api/v1/workflows/{workflow_id}/runs/"),
        Some(json!({"input": {"topic": "smoke"}, "deadline_seconds": 600})),
        Some("pg-workflow-run-key-1"),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay_flow}");
    assert_eq!(replay_flow["id"], flow_run_id);

    let (status, fetched_flow_run) = send(
        &state,
        "GET",
        &format!("/api/v1/workflow-runs/{flow_run_id}/"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{fetched_flow_run}");

    let (status, job) = send(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/scheduled-jobs/"),
        Some(json!({"name": "Smoke job", "prompt": "summarise the fleet"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{job}");
    let job_id = job["id"].as_str().unwrap().to_string();

    let (status, fired) = send(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/scheduled-jobs/{job_id}/run-now/"),
        Some(json!({})),
        None,
    )
    .await;
    assert!(status.is_success(), "{fired}");

    let (status, job_detail) = send(
        &state,
        "GET",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/scheduled-jobs/{job_id}/"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{job_detail}");
    assert_eq!(job_detail["id"], job_id);

    pool.close().await;
    drop_schema(&url, &schema).await;
}

fn init_tracing() {
    let filter = std::env::var("RUST_LOG")
        .unwrap_or_else(|_| "ai_agent_stack_api=debug,sqlx=warn".to_string());
    let _ = tracing_subscriber::fmt().with_env_filter(filter).try_init();
}

async fn send(
    state: &AppState,
    method: &str,
    uri: &str,
    body: Option<serde_json::Value>,
    idempotency_key: Option<&str>,
) -> (StatusCode, serde_json::Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-session-token", SESSION)
        .header("content-type", "application/json");
    if let Some(key) = idempotency_key {
        builder = builder.header("idempotency-key", key);
    }
    let body = body.map(|value| value.to_string()).unwrap_or_default();
    let response = router(state.clone())
        .oneshot(builder.body(Body::from(body)).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(json!(null)),
    )
}

#[tokio::test]
async fn creates_a_task_and_audit_event_through_http_on_postgres() {
    let Some(url) = database_url() else {
        return;
    };
    init_tracing();
    let (pool, scoped, schema) = scoped_schema(&url).await;
    let state = AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        scoped,
        Some("postgres-write-smoke".into()),
    ))
    .unwrap();
    state.migrate_identity().await.unwrap();
    seed(&pool).await;

    let (status, body) = post_task(&state, "pg-task-key-1").await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["task_type"], "demo.echo");
    let task_id = body["id"].as_str().unwrap().to_string();

    let (status, replay) = post_task(&state, "pg-task-key-1").await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["id"], task_id);

    let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM core_task")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 1);

    let audit: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM core_auditevent")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert!(audit >= 1, "task creation must append an audit event");

    let row = sqlx::query(
        "SELECT CAST(status AS TEXT) AS status, CAST(available_at AS TEXT) AS available_at \
         FROM core_task WHERE id = ?",
    )
    .bind(&task_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.try_get::<String, _>("status").unwrap(), "queued");
    assert!(row.try_get::<String, _>("available_at").is_ok());

    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .method("GET")
                .uri(format!(
                    "/api/v1/tenants/{TENANT}/projects/{PROJECT}/tasks/?limit=10"
                ))
                .header("x-session-token", SESSION)
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    pool.close().await;
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn restores_and_purges_an_archived_agent_through_http_on_postgres() {
    let Some(url) = database_url() else {
        return;
    };
    init_tracing();
    let (pool, scoped, schema) = scoped_schema(&url).await;
    let state = AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        scoped,
        Some("postgres-write-smoke".into()),
    ))
    .unwrap();
    state.migrate_identity().await.unwrap();
    seed(&pool).await;

    let (status, agent) = send(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agents/"),
        Some(json!({
            "name": "PG Archive Agent",
            "slug": "pg-archive-agent",
            "description": "Archive restore smoke agent",
            "draft_config": {
                "model_config_id": MODEL_CONFIG,
                "system_prompt": "Answer briefly.",
            },
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{agent}");
    let agent_id = agent["id"].as_str().unwrap().to_string();

    // Archiving happens outside this endpoint today, so put the row in the
    // archived state the archive list expects to read.
    sqlx::query("UPDATE core_agentdefinition SET is_archived = TRUE WHERE CAST(id AS TEXT) = ?")
        .bind(&agent_id)
        .execute(&pool)
        .await
        .unwrap();

    let (status, listing) = send(
        &state,
        "GET",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/archive-items/?item_type=agent"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listing}");
    assert_eq!(
        listing["count"], 1,
        "the archive list reports one item: {listing}"
    );
    let items = listing["results"].as_array().cloned().unwrap_or_default();
    assert!(
        items.iter().any(|item| item["item_id"] == agent_id),
        "the archived agent must appear in the archive list: {listing}"
    );

    let (status, restored) = send(
        &state,
        "POST",
        &format!(
            "/api/v1/tenants/{TENANT}/projects/{PROJECT}/archive-items/agent/{agent_id}/restore/"
        ),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{restored}");
    assert_eq!(restored["already_restored"], false);

    let archived_flag: i64 = sqlx::query_scalar(
        "SELECT CAST(is_archived AS INTEGER) FROM core_agentdefinition WHERE CAST(id AS TEXT) = ?",
    )
    .bind(&agent_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(archived_flag, 0, "restore must clear the archived flag");

    let (status, replay) = send(
        &state,
        "POST",
        &format!(
            "/api/v1/tenants/{TENANT}/projects/{PROJECT}/archive-items/agent/{agent_id}/restore/"
        ),
        Some(json!({})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["already_restored"], true);

    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT CAST(action AS TEXT) FROM core_archiveaction ORDER BY created_at",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        actions,
        vec!["restore".to_string()],
        "restore writes one audit row"
    );

    let created_at: Option<String> =
        sqlx::query_scalar("SELECT CAST(created_at AS TEXT) FROM core_archiveaction LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert!(
        created_at.is_some(),
        "the audit row carries a dialect timestamp"
    );

    sqlx::query("UPDATE core_agentdefinition SET is_archived = TRUE WHERE CAST(id AS TEXT) = ?")
        .bind(&agent_id)
        .execute(&pool)
        .await
        .unwrap();

    let (status, purged) = send(
        &state,
        "DELETE",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/archive-items/agent/{agent_id}/"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{purged:?}");

    let remaining: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM core_agentdefinition WHERE CAST(id AS TEXT) = ?")
            .bind(&agent_id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(remaining, 0, "purge deletes the archived item");

    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT CAST(action AS TEXT) FROM core_archiveaction ORDER BY created_at",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(actions, vec!["restore".to_string(), "purge".to_string()]);

    pool.close().await;
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn creates_and_deletes_a_knowledge_document_through_http_on_postgres() {
    let Some(url) = database_url() else {
        return;
    };
    init_tracing();
    let (pool, scoped, schema) = scoped_schema(&url).await;
    let state = AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        scoped,
        Some("postgres-write-smoke".into()),
    ))
    .unwrap();
    state.migrate_identity().await.unwrap();
    seed(&pool).await;

    let (status, base) = send(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/knowledge-bases/"),
        Some(json!({
            "name": "PG Writer KB",
            "slug": "pg-writer-kb",
            "description": "Postgres write smoke knowledge base",
            "embedding_model_id": EMBED_MODEL,
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{base}");
    let kb_id = base["id"].as_str().unwrap_or_default().to_string();
    assert!(
        !kb_id.is_empty(),
        "knowledge base creation returns an id: {base}"
    );

    let (status, document) = send(
        &state,
        "POST",
        &format!("/api/v1/knowledge-bases/{kb_id}/documents/"),
        Some(json!({
            "title": "Bare-metal rollover runbook",
            "content": "Drain the node, then move the Metal3 BareMetalHost to detached.",
            "metadata": {"source": "smoke"},
        })),
        None,
    )
    .await;
    assert!(status.is_success(), "document creation: {document}");
    let document_id = document["id"]
        .as_str()
        .or_else(|| document["document"]["id"].as_str())
        .map(str::to_string);
    assert!(
        document_id.is_some(),
        "document creation returns an id: {document}"
    );

    let checksum: String =
        sqlx::query_scalar("SELECT CAST(checksum AS TEXT) FROM core_knowledgedocument LIMIT 1")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(checksum.len(), 64, "the document keeps a sha256 checksum");

    let ingest_tasks: Vec<String> = sqlx::query_scalar(
        "SELECT CAST(task_type AS TEXT) FROM core_task WHERE CAST(task_type AS TEXT) = 'knowledge.ingest'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert_eq!(
        ingest_tasks.len(),
        1,
        "document creation enqueues one ingest task"
    );

    let available_at: Option<String> = sqlx::query_scalar(
        "SELECT CAST(available_at AS TEXT) FROM core_task WHERE CAST(task_type AS TEXT) = 'knowledge.ingest'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        available_at.is_some(),
        "the ingest task carries a dialect timestamp, not a text literal"
    );

    let (status, listing) = send(
        &state,
        "GET",
        &format!("/api/v1/knowledge-bases/{kb_id}/documents/?limit=10"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{listing}");

    let document_id = document_id.unwrap();
    let (status, deleted) = send(
        &state,
        "DELETE",
        &format!("/api/v1/knowledge-documents/{document_id}/"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::NO_CONTENT, "{deleted:?}");

    let remaining: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM core_knowledgedocument")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(remaining, 0);

    let events: Vec<String> = sqlx::query_scalar(
        "SELECT CAST(event_type AS TEXT) FROM core_auditevent WHERE CAST(event_type AS TEXT) LIKE 'knowledge.%'",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    assert!(
        events.contains(&"knowledge.document.created".to_string()),
        "document creation is audited: {events:?}"
    );

    pool.close().await;
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn promotes_a_registry_image_through_http_on_postgres() {
    let Some(url) = database_url() else {
        return;
    };
    init_tracing();
    let (pool, scoped, schema) = scoped_schema(&url).await;
    let state = AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        scoped,
        Some("postgres-write-smoke".into()),
    ))
    .unwrap();
    state.migrate_identity().await.unwrap();
    seed(&pool).await;

    let digest = format!("sha256:{}", "a".repeat(64));
    let (status, image) = send(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/registry/images/"),
        Some(json!({
            "name": "ai-agent-stack/api",
            "category": "platform",
            "digest": digest,
            "source_repository": "ghcr.io/jasonzhu12397/ai-agent-stack-api",
            "build_ref": "efe76fad",
            "size_bytes": 184_320_000_i64,
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{image}");
    let image_id = image["id"].as_str().unwrap().to_string();
    assert_eq!(image["stage"], "dev");
    assert_eq!(image["scan_status"], "pending");

    let base = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/registry/images/{image_id}");

    // Promotion must follow dev -> staging -> production, and production also
    // needs a passed scan plus a signature.
    let (status, rejected) = send(
        &state,
        "POST",
        &format!("{base}/promote/"),
        Some(json!({"stage": "staging"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{rejected}");
    assert_eq!(rejected["error"]["code"], "REGISTRY_NOT_READY");

    let (status, scanned) = send(
        &state,
        "POST",
        &format!("{base}/scan/"),
        Some(json!({"scan_status": "passed", "scan_findings": 0})),
        None,
    )
    .await;
    assert!(status.is_success(), "scan: {scanned}");
    assert_eq!(scanned["scan_status"], "passed");
    assert_eq!(scanned["status"], "ready");

    let (status, staged) = send(
        &state,
        "POST",
        &format!("{base}/promote/"),
        Some(json!({"stage": "staging"})),
        None,
    )
    .await;
    assert!(status.is_success(), "staging promotion: {staged}");
    assert_eq!(staged["stage"], "staging");

    let (status, unsigned) = send(
        &state,
        "POST",
        &format!("{base}/promote/"),
        Some(json!({"stage": "production"})),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{unsigned}");
    assert_eq!(unsigned["error"]["code"], "REGISTRY_SIGNATURE_REQUIRED");

    let (status, signed) = send(
        &state,
        "POST",
        &format!("{base}/sign/"),
        Some(json!({})),
        None,
    )
    .await;
    assert!(status.is_success(), "sign: {signed}");

    let (status, promoted) = send(
        &state,
        "POST",
        &format!("{base}/promote/"),
        Some(json!({"stage": "production"})),
        None,
    )
    .await;
    assert!(status.is_success(), "production promotion: {promoted}");
    assert_eq!(promoted["stage"], "production");

    let promoted_at: Option<String> = sqlx::query_scalar(
        "SELECT CAST(promoted_at AS TEXT) FROM core_registryimage WHERE CAST(id AS TEXT) = ?",
    )
    .bind(&image_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        promoted_at.is_some(),
        "promoted_at must be a dialect timestamp, not a text literal"
    );

    let actions: Vec<String> = sqlx::query_scalar(
        "SELECT CAST(action AS TEXT) FROM core_registryevent ORDER BY created_at",
    )
    .fetch_all(&pool)
    .await
    .unwrap();
    // The rows can share a timestamp, so compare as a multiset.
    let mut actions = actions;
    actions.sort();
    assert_eq!(
        actions,
        vec![
            "promoted".to_string(),
            "promoted".to_string(),
            "registered".to_string(),
            "scanned".to_string(),
            "signed".to_string(),
        ],
        "the registry timeline records every step"
    );

    pool.close().await;
    drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn parks_and_releases_a_workflow_run_on_an_approval_on_postgres() {
    let Some(url) = database_url() else {
        return;
    };
    init_tracing();
    let (pool, scoped, schema) = scoped_schema(&url).await;
    let state = AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        scoped,
        Some("postgres-write-smoke".into()),
    ))
    .unwrap();
    state.migrate_identity().await.unwrap();
    seed(&pool).await;

    let (status, workflow) = send(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/workflows/"),
        Some(json!({
            "name": "Approval gate flow",
            "slug": "approval-gate-flow",
            "draft_definition": {
                "nodes": [
                    {"id": "start", "type": "start", "config": {}},
                    {"id": "gate", "type": "approval", "config": {"instructions": "Confirm the drain window."}},
                    {"id": "end", "type": "end", "config": {"source_node": "gate"}},
                ],
                "edges": [
                    {"source": "start", "target": "gate"},
                    {"source": "gate", "target": "end"},
                ],
            },
        })),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{workflow}");
    let workflow_id = workflow["id"].as_str().unwrap().to_string();

    for (path, expected) in [
        (
            format!("/api/v1/workflows/{workflow_id}/validate/"),
            StatusCode::OK,
        ),
        (
            format!("/api/v1/workflows/{workflow_id}/publish/"),
            StatusCode::CREATED,
        ),
    ] {
        let (status, body) = send(&state, "POST", &path, Some(json!({})), None).await;
        assert_eq!(status, expected, "{path}: {body}");
    }

    let (status, flow_run) = send(
        &state,
        "POST",
        &format!("/api/v1/workflows/{workflow_id}/runs/"),
        Some(json!({"input": {"window": "02:00-04:00"}, "deadline_seconds": 600})),
        Some("pg-approval-run-key-1"),
    )
    .await;
    assert_eq!(status, StatusCode::ACCEPTED, "{flow_run}");
    let run_id = flow_run["id"].as_str().unwrap().to_string();

    // Drive the worker by hand: the first pass must stop at the approval gate.
    let claimed = ai_agent_stack_api::worker::run_once(&state, "smoke-worker")
        .await
        .unwrap();
    assert!(claimed, "the queued workflow run must be claimable");

    let (status, parked) = send(
        &state,
        "GET",
        &format!("/api/v1/workflow-runs/{run_id}/"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{parked}");
    assert_eq!(
        parked["task_status"], "waiting_approval",
        "the run parks on the approval gate: {parked}"
    );

    let step_status: String = sqlx::query_scalar(
        "SELECT CAST(status AS TEXT) FROM core_workflowsteprun \
         WHERE CAST(workflow_run_id AS TEXT) = ? AND node_type = 'approval'",
    )
    .bind(&run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(step_status, "awaiting_approval");

    let task_status: String = sqlx::query_scalar(
        "SELECT CAST(status AS TEXT) FROM core_task WHERE CAST(task_type AS TEXT) = 'workflow.run'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(task_status, "waiting_approval");

    let (status, approved) = send(
        &state,
        "POST",
        &format!("/api/v1/workflow-runs/{run_id}/steps/gate/approve/"),
        Some(json!({"reason": "Drain window confirmed"})),
        None,
    )
    .await;
    assert!(status.is_success(), "approval decision: {approved}");

    let (status, replay) = send(
        &state,
        "POST",
        &format!("/api/v1/workflow-runs/{run_id}/steps/gate/approve/"),
        Some(json!({"reason": "Drain window confirmed"})),
        None,
    )
    .await;
    assert_eq!(
        status,
        StatusCode::CONFLICT,
        "a second decision must not double-release the run: {replay}"
    );

    let resumed = ai_agent_stack_api::worker::run_once(&state, "smoke-worker")
        .await
        .unwrap();
    assert!(resumed, "the released run must be claimable again");

    let (status, finished) = send(
        &state,
        "GET",
        &format!("/api/v1/workflow-runs/{run_id}/"),
        None,
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{finished}");

    // core_workflowrun keeps no status of its own; the task carries it.
    let run_status: String = sqlx::query_scalar(
        "SELECT CAST(task.status AS TEXT) FROM core_task task JOIN core_workflowrun run \
         ON run.task_id = task.id WHERE CAST(run.id AS TEXT) = ?",
    )
    .bind(&run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(
        matches!(run_status.as_str(), "succeeded" | "completed" | "failed"),
        "the run must leave the approval gate once released, got {run_status}"
    );

    let finished_at: Option<String> = sqlx::query_scalar(
        "SELECT CAST(finished_at AS TEXT) FROM core_workflowrun WHERE CAST(id AS TEXT) = ?",
    )
    .bind(&run_id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert!(finished_at.is_some(), "a released run records finished_at");

    let decided: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_workflowsteprun WHERE CAST(node_type AS TEXT) = 'approval' \
         AND CAST(status AS TEXT) <> 'awaiting_approval'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(
        decided, 1,
        "the approval step moves out of awaiting_approval"
    );

    pool.close().await;
    drop_schema(&url, &schema).await;
}

// `network_evidence_drift` renders a nullable TIMESTAMP column and used to call
// SQLite's strftime unconditionally, so on PostgreSQL the query failed and the
// machine looked missing. This drives the real endpoint against real rows.
#[tokio::test]
async fn verifies_network_evidence_against_the_postgres_machine_inventory() {
    let Some(url) = database_url() else {
        return;
    };
    init_tracing();
    let (pool, scoped, schema) = scoped_schema(&url).await;
    let state = AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        scoped,
        Some("postgres-write-smoke".into()),
    ))
    .unwrap();
    state.migrate_identity().await.unwrap();
    seed(&pool).await;

    let user_id: i64 =
        sqlx::query_scalar("SELECT id FROM platform_users WHERE username = 'pg-writer'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let node = "pg-writer-node";
    sqlx::query(
        "INSERT INTO core_agentnode (id, name, node_type, cluster_name, agent_version, \
         capabilities, labels, credential_hash, status, last_seen_at, created_at, updated_at, \
         created_by_id, project_id, tenant_id, client_certificate_fingerprint) \
         VALUES (?, 'pg-writer-node', 'eph_node', '', '0.1.0', '{}', '{}', ?, 'online', \
         CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?, ?, ?, ?)",
    )
    .bind(node)
    .bind("0".repeat(64))
    .bind(user_id)
    .bind(PROJECT)
    .bind(TENANT)
    .bind("3".repeat(64))
    .execute(&pool)
    .await
    .unwrap();

    let machine = "pg-writer-machine";
    sqlx::query(
        "INSERT INTO core_agentmachine (id, inventory_revision, vendor, product_name, system_uuid, \
         identity_material, identity_fingerprint, identity_status, identity_conflicts, \
         hardware_inventory, inventory_source, observed_at, bmc_credential_ref, bmh_name, \
         capi_machine_name, kubernetes_node_name, lifecycle_state, created_at, updated_at, \
         agent_node_id, project_id, tenant_id, bmc_endpoint, bmc_trust_bundle_ref, bmc_tls_verify, \
         bmc_configured_at, bmc_identity_evidence) \
         VALUES (?, 7, 'Dell', 'R750', 'system-uuid-1', '{}', ?, 'verified', '[]', '{\"nics\":2}', \
         'bmc', TIMESTAMP '2026-01-02 03:04:05', '', '', '', '', 'discovered', \
         CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?, ?, ?, '', '', TRUE, NULL, '{}')",
    )
    .bind(machine)
    .bind("1".repeat(64))
    .bind(node)
    .bind(PROJECT)
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();

    let deployment = "pg-writer-deployment";
    let spec = json!({
        "cluster_name": "pg-writer-cluster",
        "network_evidence": [{
            "machine_id": machine,
            "inventory_revision": 7,
            "observed_at": "2026-01-02T03:04:05",
        }],
    });
    sqlx::query(
        "INSERT INTO core_clusterdeployment (id, cluster_name, kubernetes_version, spec, status, \
         idempotency_key, plan_hash, created_at, updated_at, eph_node_id, project_id, \
         requested_by_id, tenant_id) \
         VALUES (?, 'pg-writer-cluster', 'v1.31.0', ?, 'preflight_queued', 'pg-writer-evidence', ?, \
         CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?, ?, ?, ?)",
    )
    .bind(deployment)
    .bind(spec.to_string())
    .bind("2".repeat(64))
    .bind(node)
    .bind(PROJECT)
    .bind(user_id)
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();

    let uri = format!("/api/v1/cluster-deployments/{deployment}/network/evidence/verify/");
    let (status, body) = send(&state, "POST", &uri, None, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "current", "{body}");
    assert_eq!(body["checked_machines"], 1, "{body}");

    // A revision bump must surface as drift, which proves the observed_at value
    // was actually compared rather than dropped by a swallowed query error.
    sqlx::query("UPDATE core_agentmachine SET inventory_revision = 9 WHERE id = ?")
        .bind(machine)
        .execute(&pool)
        .await
        .unwrap();
    let (status, body) = send(&state, "POST", &uri, None, None).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["status"], "drift", "{body}");
    assert_eq!(body["drift"][0]["code"], "NETWORK_EVIDENCE_STALE", "{body}");

    drop_schema(&url, &schema).await;
}

// The two heartbeat freshness guards inside the chat tools compared timestamps
// with SQLite's `datetime('now', '-N seconds')`, which PostgreSQL rejects. A
// rejected query and a stale node both look like "offline", so the assertion
// pins the code that must *not* come back.
#[tokio::test]
async fn treats_fresh_heartbeats_as_online_on_postgres() {
    let Some(url) = database_url() else {
        return;
    };
    init_tracing();
    let (pool, scoped, schema) = scoped_schema(&url).await;
    let state = AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        scoped,
        Some("postgres-write-smoke".into()),
    ))
    .unwrap();
    state.migrate_identity().await.unwrap();
    seed(&pool).await;

    let user_id: i64 =
        sqlx::query_scalar("SELECT id FROM platform_users WHERE username = 'pg-writer'")
            .fetch_one(&pool)
            .await
            .unwrap();
    for (index, (id, node_type)) in [
        ("pg-writer-eph", "eph_node"),
        ("pg-writer-runner", "local_runner"),
    ]
    .into_iter()
    .enumerate()
    {
        sqlx::query(
            "INSERT INTO core_agentnode (id, name, node_type, cluster_name, agent_version, \
             capabilities, labels, credential_hash, status, last_seen_at, created_at, updated_at, \
             created_by_id, project_id, tenant_id, client_certificate_fingerprint) \
             VALUES (?, ?, ?, '', '0.1.0', '{}', '{}', ?, 'online', CURRENT_TIMESTAMP, \
             CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?, ?, ?, ?)",
        )
        .bind(id)
        .bind(id)
        .bind(node_type)
        .bind("0".repeat(64))
        .bind(user_id)
        .bind(PROJECT)
        .bind(TENANT)
        .bind(format!("{:064}", index))
        .execute(&pool)
        .await
        .unwrap();
    }

    let scope = chat_tools::ToolScope {
        state: None,
        pool: &pool,
        postgres: true,
        tenant_id: TENANT,
        project_id: PROJECT,
        thread_id: "pg-writer-thread",
        user_id,
        execution_target: "cloud",
    };
    let plan = chat_tools::execute(
        &scope,
        "stack_plan_deployment",
        &json!({
            "eph_node_id": "pg-writer-eph",
            "cluster_name": "pg-writer-plan",
            "kubernetes_version": "v1.31.0",
        }),
    )
    .await;
    let plan = plan.expect("the plan tool must see a fresh heartbeat");
    assert_eq!(plan["created"], true, "{plan}");
    assert_eq!(plan["deployment"]["eph_node"], "pg-writer-eph", "{plan}");

    // local_system_info belongs to the local runner boundary, not the Cloud
    // control plane, so the probe runs under its own scope. No runner process
    // answers here, so the run must reach the dispatch step and expire there;
    // "offline" or DATABASE_ERROR would mean the lookup failed.
    let local_scope = chat_tools::ToolScope {
        execution_target: "local",
        ..scope
    };
    let local = chat_tools::execute(&local_scope, "local_system_info", &json!({})).await;
    match local {
        Ok(value) => assert_eq!(value["ok"], true, "{value}"),
        Err((code, detail)) => {
            assert_eq!(code, "LOCAL_COMMAND_TIMEOUT", "{detail}");
            assert!(detail.contains("pg-writer-runner"), "{detail}");
        }
    }

    drop_schema(&url, &schema).await;
}

// The REST create endpoint built its INSERT without plan_hash, which is NOT NULL
// in both schemas, so every cluster creation failed with a constraint error
// nobody saw because no test created a deployment over HTTP.
#[tokio::test]
async fn creates_a_cluster_deployment_through_http_on_postgres() {
    let Some(url) = database_url() else {
        return;
    };
    init_tracing();
    let (pool, scoped, schema) = scoped_schema(&url).await;
    let state = AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        scoped,
        Some("postgres-write-smoke".into()),
    ))
    .unwrap();
    state.migrate_identity().await.unwrap();
    seed(&pool).await;

    let user_id: i64 =
        sqlx::query_scalar("SELECT id FROM platform_users WHERE username = 'pg-writer'")
            .fetch_one(&pool)
            .await
            .unwrap();
    let node = "a1b2c3d4-0000-4000-8000-000000000001";
    sqlx::query(
        "INSERT INTO core_agentnode (id, name, node_type, cluster_name, agent_version, \
         capabilities, labels, credential_hash, status, last_seen_at, created_at, updated_at, \
         created_by_id, project_id, tenant_id, client_certificate_fingerprint) \
         VALUES (?, 'pg-writer-eph', 'eph_node', '', '0.1.0', '{}', '{}', ?, 'online', \
         CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?, ?, ?, ?)",
    )
    .bind(node)
    .bind("0".repeat(64))
    .bind(user_id)
    .bind(PROJECT)
    .bind(TENANT)
    .bind("4".repeat(64))
    .execute(&pool)
    .await
    .unwrap();

    // The plan gate refuses an empty fleet, so give the project one usable
    // machine: BMC endpoint plus credential ref plus an unambiguous boot NIC.
    sqlx::query(
        r#"INSERT INTO core_agentmachine (id, inventory_revision, vendor, product_name, system_uuid,
         identity_material, identity_fingerprint, identity_status, identity_conflicts,
         hardware_inventory, inventory_source, observed_at, bmc_credential_ref, bmh_name,
         capi_machine_name, kubernetes_node_name, lifecycle_state, created_at, updated_at,
         agent_node_id, project_id, tenant_id, bmc_endpoint, bmc_trust_bundle_ref, bmc_tls_verify,
         bmc_configured_at, bmc_identity_evidence)
         VALUES ('pg-writer-rest-machine', 1, 'Dell', 'R750', 'rest-uuid', '{}', ?, 'verified', '[]',
         '{"boot_mac":"aa:bb:cc:dd:ee:01","cpu_cores":16,"ram_mib":65536,"disk_gib":480}',
         'bmc', CURRENT_TIMESTAMP, 'pg-writer-rest-bmc', 'pg-writer-rest-machine', '', '',
         'discovered', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?, ?, ?, 'https://10.0.0.9', '', TRUE,
         NULL, '{}')"#, 
    )
    .bind("5".repeat(64))
    .bind(node)
    .bind(PROJECT)
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();

    let uri = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/cluster-deployments/");
    let (status, body) = send(
        &state,
        "POST",
        &uri,
        Some(json!({
            "eph_node_id": node,
            "cluster_spec": {
                "cluster_name": "pg-writer-rest",
                "kubernetes_version": "v1.31.0",
                "image_url": "https://images.example.test/ubuntu-24.04.qcow2",
                "control_plane_replicas": 1,
                "worker_replicas": 0,
            },
        })),
        Some("pg-writer-rest-deploy"),
    )
    .await;
    // The row is inserted before Cloud Control is asked to accept it, so a
    // dispatch failure (no EPH agent answers here) still proves the INSERT ran.
    // No EPH command transport exists in this test, so Cloud Control answers
    // CLOUD_CONTROL_NOT_CONFIGURED after the row is already written.
    assert!(
        matches!(
            status,
            StatusCode::ACCEPTED | StatusCode::SERVICE_UNAVAILABLE
        ),
        "{status} {body}"
    );
    let plan_hash: Option<String> = sqlx::query_scalar(
        "SELECT plan_hash FROM core_clusterdeployment WHERE idempotency_key = ?",
    )
    .bind("pg-writer-rest-deploy")
    .fetch_optional(&pool)
    .await
    .unwrap();
    let plan_hash = plan_hash.expect("the deployment row must carry a plan hash");
    assert_eq!(plan_hash.len(), 64, "{plan_hash}");

    drop_schema(&url, &schema).await;
}
