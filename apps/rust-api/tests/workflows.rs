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
const OWNER_SESSION: &str = "owner-session";
const VIEWER_SESSION: &str = "viewer-session";
const OUTSIDER_SESSION: &str = "outsider-session";
const OTHER_TENANT: &str = "33333333-3333-3333-3333-333333333333";
const OTHER_PROJECT: &str = "44444444-4444-4444-4444-444444444444";

async fn state() -> (AppState, String) {
    let path =
        std::env::temp_dir().join(format!("rust-workflows-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    for statement in [

        "CREATE TABLE platform_users (id INTEGER PRIMARY KEY, username VARCHAR(150) NOT NULL UNIQUE, email VARCHAR(254) NOT NULL DEFAULT '', is_staff INTEGER NOT NULL DEFAULT 0, is_active INTEGER NOT NULL DEFAULT 1)",

        "CREATE TABLE platform_credentials (user_id INTEGER NOT NULL, credential_type VARCHAR(32) NOT NULL, credential_hash TEXT NOT NULL, PRIMARY KEY (user_id, credential_type))",

        "CREATE TABLE rust_sessions (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, expires_at DATETIME NOT NULL, created_at DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE platform_session_activity (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, created_at DATETIME NOT NULL, last_activity DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE core_tenant (id TEXT PRIMARY KEY, name VARCHAR(120) NOT NULL, slug VARCHAR(80) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_tenantmembership (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_project (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, name VARCHAR(120) NOT NULL, slug VARCHAR(80) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_projectmembership (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_auditevent (id TEXT PRIMARY KEY, tenant_id TEXT, project_id TEXT, actor_id INTEGER, event_type VARCHAR(120) NOT NULL, resource_type VARCHAR(80) NOT NULL, resource_id VARCHAR(64) NOT NULL, outcome VARCHAR(16) NOT NULL, request_id VARCHAR(64) NOT NULL, remote_addr TEXT, user_agent VARCHAR(256) NOT NULL, metadata TEXT NOT NULL, previous_hash VARCHAR(64) NOT NULL, event_hash VARCHAR(64) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_workflowdefinition (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, created_by_id INTEGER NOT NULL, name VARCHAR(120) NOT NULL, slug VARCHAR(80) NOT NULL, description TEXT NOT NULL, draft_definition TEXT NOT NULL, current_version INTEGER NOT NULL, is_archived BOOLEAN NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, UNIQUE (project_id, slug))",
        "CREATE TABLE core_workflowversion (id TEXT PRIMARY KEY, workflow_id TEXT NOT NULL, version INTEGER NOT NULL, definition_snapshot TEXT NOT NULL, created_by_id INTEGER NOT NULL, published_at DATETIME NOT NULL, UNIQUE (workflow_id, version))",
        "CREATE TABLE core_workflowsteprun (id TEXT PRIMARY KEY, workflow_run_id TEXT NOT NULL, node_id TEXT NOT NULL, node_type TEXT NOT NULL, status TEXT NOT NULL, input_data TEXT, output_data TEXT, error TEXT, attempt INTEGER NOT NULL DEFAULT 0, started_at DATETIME NULL, finished_at DATETIME NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_task (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, created_by_id INTEGER NOT NULL, task_type TEXT NOT NULL, payload TEXT NOT NULL, result TEXT, error TEXT, status TEXT NOT NULL, idempotency_key TEXT NOT NULL, attempts INTEGER NOT NULL, max_attempts INTEGER NOT NULL, available_at DATETIME NOT NULL, lease_owner TEXT, lease_token TEXT, lease_expires_at DATETIME, heartbeat_at DATETIME, cancel_requested_at DATETIME, started_at DATETIME, finished_at DATETIME, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, UNIQUE (tenant_id, idempotency_key))",
        "CREATE TABLE core_workflowrun (id TEXT PRIMARY KEY, input_data TEXT NOT NULL, state TEXT NOT NULL, output_data TEXT, created_at DATETIME NOT NULL, finished_at DATETIME NULL, task_id TEXT NOT NULL UNIQUE, workflow_version_id TEXT NOT NULL, deadline_at DATETIME NULL)",
        "CREATE TABLE core_workflowwebhook (id TEXT PRIMARY KEY, workflow_id TEXT NOT NULL, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, token_hash TEXT NOT NULL UNIQUE, label TEXT NOT NULL DEFAULT '', enabled INTEGER NOT NULL DEFAULT 1, created_by_id INTEGER NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, last_triggered_at DATETIME NULL)",
        "CREATE TABLE core_workflowschedule (id TEXT PRIMARY KEY, workflow_id TEXT NOT NULL, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, cron TEXT NOT NULL, input_data TEXT NOT NULL, enabled INTEGER NOT NULL DEFAULT 1, created_by_id INTEGER NOT NULL, next_run_at DATETIME NOT NULL, last_run_at DATETIME NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_workflowrunlog (id TEXT PRIMARY KEY, workflow_run_id TEXT NOT NULL, level TEXT NOT NULL, message TEXT NOT NULL, node_id TEXT NULL, metadata TEXT NOT NULL DEFAULT '{}', created_at DATETIME NOT NULL)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    for (id, username) in [(1, "alice"), (2, "carol"), (3, "mallory")] {
        sqlx::query(
            "INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (?, ?, ?, 0, 1)",
        )
        .bind(id)
        .bind(username)
        .bind(format!("{username}@example.com"))
        .execute(&pool)
        .await
        .unwrap();
    }
    sqlx::query("INSERT INTO core_tenant (id, name, slug, created_at) VALUES (?, 'Acme', 'acme', datetime('now'))")
        .bind(TENANT)
        .execute(&pool)
        .await
        .unwrap();
    for (user, role) in [(1, "owner"), (2, "viewer")] {
        sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES (?, ?, ?, ?, datetime('now'))")
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(TENANT)
            .bind(user)
            .bind(role)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO core_project (id, tenant_id, name, slug, created_at) VALUES (?, ?, 'Console', 'console', datetime('now'))")
        .bind(PROJECT)
        .bind(TENANT)
        .execute(&pool)
        .await
        .unwrap();
    for (user, role) in [(1, "admin"), (2, "viewer")] {
        sqlx::query("INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) VALUES (?, ?, ?, ?, datetime('now'))")
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(PROJECT)
            .bind(user)
            .bind(role)
            .execute(&pool)
            .await
            .unwrap();
    }
    sqlx::query("INSERT INTO core_tenant (id, name, slug, created_at) VALUES (?, 'Other', 'other', datetime('now'))").bind(OTHER_TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES (?, ?, 3, 'owner', datetime('now'))").bind(uuid::Uuid::new_v4().to_string()).bind(OTHER_TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_project (id, tenant_id, name, slug, created_at) VALUES (?, ?, 'Other', 'other', datetime('now'))").bind(OTHER_PROJECT).bind(OTHER_TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) VALUES (?, ?, 3, 'admin', datetime('now'))").bind(uuid::Uuid::new_v4().to_string()).bind(OTHER_PROJECT).execute(&pool).await.unwrap();
    for (session, user) in [
        (OWNER_SESSION, 1),
        (VIEWER_SESSION, 2),
        (OUTSIDER_SESSION, 3),
    ] {
        let data = session_token_hash(session);
        sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, ?, datetime('now', '+1 day'), CURRENT_TIMESTAMP)").bind(&data).bind(user).execute(&pool).await.unwrap();
    }
    pool.close().await;
    let config = Config::for_test("127.0.0.1:0".into(), url, Some(SECRET.to_string()));
    (AppState::new(config).unwrap(), path.display().to_string())
}

async fn call(
    state: &AppState,
    method: &str,
    uri: &str,
    session: &str,
    body: Value,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-session-token", session)
        .header("content-type", "application/json")
        .body(Body::from(body.to_string()))
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
    (status, value)
}

#[tokio::test]
async fn creates_and_reads_workflow_drafts() {
    let (state, _path) = state().await;
    let collection = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/workflows/");
    let draft = json!({"nodes": [{"id": "start", "type": "input"}], "edges": []});
    let (status, body) = call(
        &state,
        "POST",
        &collection,
        OWNER_SESSION,
        json!({"name": "Onboarding", "slug": "onboarding", "description": "Draft", "draft_definition": draft}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["name"], "Onboarding");
    assert_eq!(body["slug"], "onboarding");
    assert_eq!(body["draft_definition"]["nodes"][0]["id"], "start");
    assert_eq!(body["current_version"], 0);
    assert_eq!(body["is_archived"], false);
    assert!(body["created_at"].as_str().is_some());
    let workflow_id = body["id"].as_str().unwrap().to_string();

    let (status, list) = call(&state, "GET", &collection, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);
    assert_eq!(list[0]["id"], workflow_id);
    assert!(list[0]["created_at"].as_str().is_some());

    let detail = format!("/api/v1/workflows/{workflow_id}/");
    let (status, body) = call(&state, "GET", &detail, VIEWER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["id"], workflow_id);
}

#[tokio::test]
async fn a_workflow_id_does_not_cross_tenants() {
    let (state, _path) = state().await;
    let collection = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/workflows/");
    let (status, body) = call(
        &state,
        "POST",
        &collection,
        OWNER_SESSION,
        json!({"name": "Private", "slug": "private", "draft_definition": {"nodes": [], "edges": []}}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let workflow_id = body["id"].as_str().unwrap();
    for (method, path, payload) in [
        (
            "GET",
            format!("/api/v1/workflows/{workflow_id}/"),
            json!({}),
        ),
        (
            "PATCH",
            format!("/api/v1/workflows/{workflow_id}/"),
            json!({"name": "Stolen"}),
        ),
        (
            "POST",
            format!("/api/v1/workflows/{workflow_id}/publish/"),
            json!({}),
        ),
        (
            "GET",
            format!("/api/v1/workflows/{workflow_id}/runs/"),
            json!({}),
        ),
        (
            "POST",
            format!("/api/v1/workflows/{workflow_id}/validate/"),
            json!({}),
        ),
    ] {
        let (status, body) = call(&state, method, &path, OUTSIDER_SESSION, payload).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}: {body}");
    }
    let (status, _) = call(
        &state,
        "GET",
        &format!("/api/v1/tenants/{OTHER_TENANT}/projects/{OTHER_PROJECT}/workflows/"),
        OUTSIDER_SESSION,
        json!({}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

#[tokio::test]
async fn enforces_slug_uniqueness_editor_rights_and_archive_lock() {
    let (state, _path) = state().await;
    let collection = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/workflows/");
    let (status, _) = call(
        &state,
        "POST",
        &collection,
        OWNER_SESSION,
        json!({"name": "Flow", "slug": "flow", "draft_definition": {"nodes": [], "edges": []}}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);

    let (status, _) = call(
        &state,
        "POST",
        &collection,
        OWNER_SESSION,
        json!({"name": "Other", "slug": "flow"}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = call(
        &state,
        "POST",
        &collection,
        VIEWER_SESSION,
        json!({"name": "Viewer Flow", "slug": "viewer-flow"}),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn updates_draft_and_rejects_archived_mutation() {
    let (state, path) = state().await;
    let collection = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/workflows/");
    let (_, body) = call(
        &state,
        "POST",
        &collection,
        OWNER_SESSION,
        json!({"name": "Flow", "slug": "flow", "draft_definition": {"nodes": [], "edges": []}}),
    )
    .await;
    let workflow_id = body["id"].as_str().unwrap().to_string();
    let detail = format!("/api/v1/workflows/{workflow_id}/");

    let (status, body) = call(
        &state,
        "PATCH",
        &detail,
        OWNER_SESSION,
        json!({"name": "Renamed", "draft_definition": {"nodes": [{"id": "a"}], "edges": [{"source": "a", "target": "b"}]}}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["name"], "Renamed");
    assert_eq!(body["draft_definition"]["edges"][0]["target"], "b");

    let pool = sqlx::AnyPool::connect(&format!("sqlite://{path}"))
        .await
        .unwrap();
    sqlx::query("UPDATE core_workflowdefinition SET is_archived = 1 WHERE CAST(id AS TEXT) = ?")
        .bind(&workflow_id)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;

    let (status, _) = call(
        &state,
        "PATCH",
        &detail,
        OWNER_SESSION,
        json!({"name": "Should Fail"}),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT);

    let (status, list) = call(&state, "GET", &collection, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert!(list.as_array().unwrap().is_empty());
}

#[tokio::test]
async fn validates_and_publishes_a_workflow() {
    let (state, _path) = state().await;
    let collection = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/workflows/");
    let definition = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "end", "type": "end", "config": {"source_node": "start"}}
        ],
        "edges": [{"source": "start", "target": "end"}],
        "ui": {"node_positions": {"start": {"x": 10, "y": 20}, "end": {"x": 300, "y": 20}}}
    });
    let (status, body) = call(
        &state,
        "POST",
        &collection,
        OWNER_SESSION,
        json!({"name": "Publishable", "slug": "publishable", "draft_definition": definition}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let workflow_id = body["id"].as_str().unwrap().to_string();

    let validate_uri = format!("/api/v1/workflows/{workflow_id}/validate/");
    let (status, body) = call(&state, "POST", &validate_uri, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["is_valid"], true);
    assert_eq!(body["node_count"], 2);
    assert_eq!(body["edge_count"], 1);
    assert_eq!(body["execution_layers"][0][0], "start");
    assert_eq!(body["execution_layers"][1][0], "end");

    let publish_uri = format!("/api/v1/workflows/{workflow_id}/publish/");
    let (status, body) = call(&state, "POST", &publish_uri, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["version"], 1);
    assert_eq!(body["workflow_id"], workflow_id);
    assert_eq!(body["definition_snapshot"]["edges"][0]["target"], "end");

    let (status, body) = call(&state, "POST", &publish_uri, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::CREATED);
    assert_eq!(body["version"], 2);
}

#[tokio::test]
async fn rejects_invalid_graphs_and_non_editors() {
    let (state, _path) = state().await;
    let collection = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/workflows/");
    let (status, body) = call(
        &state,
        "POST",
        &collection,
        OWNER_SESSION,
        json!({"name": "Broken", "slug": "broken", "draft_definition": {
            "nodes": [{"id": "start", "type": "start", "config": {}}],
            "edges": []
        }}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED);
    let workflow_id = body["id"].as_str().unwrap().to_string();

    let validate_uri = format!("/api/v1/workflows/{workflow_id}/validate/");
    let (status, body) = call(&state, "POST", &validate_uri, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["is_valid"], false);
    assert!(body["errors"][0].as_str().unwrap().contains("2 and 50"));

    let publish_uri = format!("/api/v1/workflows/{workflow_id}/publish/");
    let (status, _) = call(&state, "POST", &publish_uri, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, _) = call(&state, "POST", &publish_uri, VIEWER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
}

#[tokio::test]
async fn project_viewers_cannot_start_workflow_runs() {
    let (state, _path) = state().await;
    let collection = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/workflows/");
    let definition = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "end", "type": "end", "config": {"source_node": "start"}}
        ],
        "edges": [{"source": "start", "target": "end"}]
    });
    let (status, body) = call(
        &state,
        "POST",
        &collection,
        OWNER_SESSION,
        json!({"name": "Runnable", "slug": "runnable", "draft_definition": definition}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let workflow_id = body["id"].as_str().unwrap().to_string();
    let publish_uri = format!("/api/v1/workflows/{workflow_id}/publish/");
    let (status, body) = call(&state, "POST", &publish_uri, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let run_uri = format!("/api/v1/workflows/{workflow_id}/runs/");
    let request = Request::builder()
        .method("POST")
        .uri(&run_uri)
        .header("x-session-token", VIEWER_SESSION)
        .header("idempotency-key", "viewer-run-key")
        .header("content-type", "application/json")
        .body(Body::from(json!({"input": {}}).to_string()))
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
}

async fn public_call(
    state: &AppState,
    uri: &str,
    body: Value,
    key: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri(uri)
        .header("content-type", "application/json");
    if let Some(key) = key {
        request = request.header("idempotency-key", key);
    }
    let response = router(state.clone())
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn webhooks_create_published_runs_and_rotate_on_revoke() {
    let (state, _path) = state().await;
    let collection = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/workflows/");
    let definition = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "end", "type": "end", "config": {"source_node": "start"}}
        ],
        "edges": [{"source": "start", "target": "end"}]
    });
    let (status, body) = call(
        &state,
        "POST",
        &collection,
        OWNER_SESSION,
        json!({"name": "Hooked", "slug": "hooked", "draft_definition": definition}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let workflow_id = body["id"].as_str().unwrap().to_string();
    let publish_uri = format!("/api/v1/workflows/{workflow_id}/publish/");
    let (status, _) = call(&state, "POST", &publish_uri, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::CREATED);

    let hooks_uri =
        format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/workflows/{workflow_id}/webhooks/");
    let (status, hook) = call(
        &state,
        "POST",
        &hooks_uri,
        OWNER_SESSION,
        json!({"label": "CI"}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{hook}");
    assert_eq!(hook["label"], "CI");
    let hook_id = hook["id"].as_str().unwrap().to_string();
    let path = hook["path"].as_str().unwrap().to_string();

    let (status, first) =
        public_call(&state, &path, json!({"commit": "abc"}), Some("ci-run-1")).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{first}");
    let run_id = first["run_id"].as_str().unwrap().to_string();

    let (status, replay) =
        public_call(&state, &path, json!({"commit": "abc"}), Some("ci-run-1")).await;
    assert_eq!(status, StatusCode::OK, "{replay}");
    assert_eq!(replay["run_id"], run_id);

    let (status, list) = call(&state, "GET", &hooks_uri, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);

    let revoke = format!("/api/v1/workflow-webhooks/{hook_id}/");
    let request = Request::builder()
        .method("DELETE")
        .uri(&revoke)
        .header("x-session-token", OWNER_SESSION)
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);

    let (status, _) = public_call(&state, &path, json!({"commit": "abc"}), None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn schedules_queue_once_when_due_and_stop_after_delete() {
    let (state, _path) = state().await;
    let collection = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/workflows/");
    let definition = json!({
        "nodes": [
            {"id": "start", "type": "start", "config": {}},
            {"id": "end", "type": "end", "config": {"source_node": "start"}}
        ],
        "edges": [{"source": "start", "target": "end"}]
    });
    let (status, body) = call(
        &state,
        "POST",
        &collection,
        OWNER_SESSION,
        json!({"name": "Timed", "slug": "timed", "draft_definition": definition}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    let workflow_id = body["id"].as_str().unwrap().to_string();
    let publish_uri = format!("/api/v1/workflows/{workflow_id}/publish/");
    let (status, _) = call(&state, "POST", &publish_uri, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::CREATED);

    let schedules_uri =
        format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/workflows/{workflow_id}/schedules/");
    let (status, schedule) = call(
        &state,
        "POST",
        &schedules_uri,
        OWNER_SESSION,
        json!({"cron": "*/5 * * * *", "input": {"tick": 1}}),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{schedule}");
    let schedule_id = schedule["id"].as_str().unwrap().to_string();
    assert_eq!(schedule["timezone"], "UTC");
    assert_eq!(schedule["enabled"], true);

    let (status, list) = call(&state, "GET", &schedules_uri, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap().len(), 1);

    // Move the occurrence into the past so the dispatcher can claim it.
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query("UPDATE core_workflowschedule SET next_run_at = ? WHERE id = ?")
        .bind("2020-01-01 00:00:00")
        .bind(&schedule_id)
        .execute(pool)
        .await
        .unwrap();
    let queued = ai_agent_stack_api::workflow_schedules::dispatch_due(&state, 5)
        .await
        .unwrap();
    assert_eq!(queued, 1);
    let again = ai_agent_stack_api::workflow_schedules::dispatch_due(&state, 5)
        .await
        .unwrap();
    assert_eq!(again, 0);

    let runs = format!("/api/v1/workflows/{workflow_id}/runs/");
    let (status, runs_body) = call(&state, "GET", &runs, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{runs_body}");
    let rows = runs_body.as_array().expect("run list");
    assert_eq!(rows.len(), 1);
    let run_id = rows[0]["id"].as_str().unwrap().to_string();
    let logs_uri = format!("/api/v1/workflow-runs/{run_id}/logs/");
    let (status, logs) = call(&state, "GET", &logs_uri, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::OK, "{logs}");
    let entries = logs["logs"].as_array().expect("log list");
    assert!(!entries.is_empty());
    assert!(entries.iter().any(|entry| entry["message"]
        .as_str()
        .is_some_and(|message| message.contains("queued by schedule"))));

    let delete = format!("/api/v1/workflow-schedules/{schedule_id}/");
    let request = Request::builder()
        .method("DELETE")
        .uri(&delete)
        .header("x-session-token", OWNER_SESSION)
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let (status, list) = call(&state, "GET", &schedules_uri, OWNER_SESSION, json!({})).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(list.as_array().unwrap()[0]["enabled"], false);
}
