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
const NODE: &str = "33333333-3333-3333-3333-333333333333";
const SESSION: &str = "owner-session";

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-cluster-{}.sqlite3", uuid::Uuid::new_v4()));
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
        "CREATE TABLE core_agentmachine (id TEXT PRIMARY KEY, tenant_id TEXT, project_id TEXT NOT NULL, agent_node_id TEXT, bmh_name VARCHAR(120) NOT NULL DEFAULT '', bmc_endpoint VARCHAR(200) NOT NULL DEFAULT '', bmc_credential_ref VARCHAR(200) NOT NULL DEFAULT '', bmc_tls_verify INTEGER NOT NULL DEFAULT 1, hardware_inventory TEXT NOT NULL DEFAULT '{}', identity_status VARCHAR(32) NOT NULL DEFAULT 'unknown', inventory_revision INTEGER NOT NULL DEFAULT 0, observed_at DATETIME)",
        "CREATE TABLE core_agentnode (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, name VARCHAR(120) NOT NULL, node_type VARCHAR(32) NOT NULL, status VARCHAR(32) NOT NULL, labels TEXT NOT NULL DEFAULT '{}', last_seen_at DATETIME, created_at DATETIME, updated_at DATETIME)",
        "CREATE TABLE core_clusterdeployment (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, eph_node_id TEXT NOT NULL, target_node_id TEXT, requested_by_id INTEGER NOT NULL, cluster_name VARCHAR(120) NOT NULL, kubernetes_version VARCHAR(40) NOT NULL, spec TEXT NOT NULL, plan_hash TEXT NOT NULL, plan_result TEXT NOT NULL, preflight_result TEXT NOT NULL, status VARCHAR(32) NOT NULL, idempotency_key VARCHAR(128) NOT NULL, error TEXT NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, started_at DATETIME, finished_at DATETIME)",
        "CREATE TABLE core_agentcommand (id TEXT PRIMARY KEY, command_type VARCHAR(64) NOT NULL, deployment_id TEXT, status VARCHAR(24) NOT NULL, created_at DATETIME NOT NULL, started_at DATETIME, finished_at DATETIME)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (1, 'alice', 'alice@example.com', 0, 1)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenant (id, name, slug, created_at) VALUES (?, 'Acme', 'acme', datetime('now'))")
        .bind(TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES (?, ?, 1, 'owner', datetime('now'))")
        .bind(uuid::Uuid::new_v4().to_string()).bind(TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_project (id, tenant_id, name, slug, created_at) VALUES (?, ?, 'Console', 'console', datetime('now'))")
        .bind(PROJECT).bind(TENANT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) VALUES ('pm1', ?, 1, 'editor', datetime('now'))")
        .bind(PROJECT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_agentnode (id, tenant_id, project_id, name, node_type, status, last_seen_at, created_at, updated_at) VALUES (?, ?, ?, 'eph-1', 'eph_node', 'online', datetime('now'), datetime('now'), datetime('now'))")
        .bind(NODE).bind(TENANT).bind(PROJECT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_agentmachine (id, tenant_id, project_id, agent_node_id, bmh_name, bmc_endpoint, bmc_credential_ref, bmc_tls_verify, hardware_inventory, identity_status, inventory_revision, observed_at) VALUES ('machine-1', ?, ?, ?, 'node-1', 'https://10.0.0.10', 'vault://bmc/node-1', 1, '{\"nics\":[{\"name\":\"eno1\",\"mac\":\"aa:bb:cc:dd:ee:01\",\"pxe\":true}]}', 'verified', 3, datetime('now'))")
        .bind(TENANT).bind(PROJECT).bind(NODE).execute(&pool).await.unwrap();
    let observed: String =
        sqlx::query_scalar("SELECT strftime('%Y-%m-%d %H:%M:%f', observed_at) FROM core_agentmachine WHERE id = 'machine-1'")
            .fetch_one(&pool)
            .await
            .unwrap();
    sqlx::query("INSERT INTO core_clusterdeployment (id, tenant_id, project_id, eph_node_id, target_node_id, requested_by_id, cluster_name, kubernetes_version, spec, plan_hash, plan_result, preflight_result, status, idempotency_key, error, created_at, updated_at) VALUES ('deploy-2', ?, ?, ?, NULL, 1, 'lab-cluster', 'v1.31.0', ?, ?, '{}', '{}', 'provisioning', 'key-2', '', datetime('now'), datetime('now'))")
        .bind(TENANT)
        .bind(PROJECT)
        .bind(NODE)
        .bind(serde_json::json!({"cluster_name": "lab-cluster", "network_evidence": [{"machine_id": "machine-1", "inventory_revision": 3, "observed_at": observed}]}).to_string())
        .bind("0".repeat(64))
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(r#"INSERT INTO core_clusterdeployment (id, tenant_id, project_id, eph_node_id, target_node_id, requested_by_id, cluster_name, kubernetes_version, spec, plan_hash, plan_result, preflight_result, status, idempotency_key, error, created_at, updated_at, started_at, finished_at) VALUES ('deploy-1', ?, ?, ?, NULL, 1, 'lab-cluster', 'v1.31.0', '{"cluster_name":"lab-cluster","network_spec_version":2}', '1111111111111111111111111111111111111111111111111111111111111111', '{"cloud_control":{"deployment_id":"deploy-1"}}', '{"ok":true}', 'provisioning', 'key-1', '{}', datetime('now'), datetime('now'), NULL, NULL)"#)
        .bind(TENANT).bind(PROJECT).bind(NODE).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_agentcommand (id, command_type, deployment_id, status, created_at, finished_at) VALUES ('cmd-1', 'eph.preflight', 'deploy-1', 'succeeded', datetime('now', '-2 minute'), datetime('now', '-1 minute'))")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_agentcommand (id, command_type, deployment_id, status, created_at) VALUES ('cmd-2', 'eph.controlstack.apply', 'deploy-1', 'running', datetime('now'))")
        .execute(&pool).await.unwrap();
    let data = session_token_hash(SESSION);
    sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, 1, datetime('now', '+1 day'), CURRENT_TIMESTAMP)").bind(&data).execute(&pool).await.unwrap();
    pool.close().await;
    let config = Config::for_test("127.0.0.1:0".into(), url, Some(SECRET.to_string()));
    AppState::new(config).unwrap()
}

async fn call(state: &AppState, method: &str, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-session-token", SESSION)
        .body(Body::empty())
        .unwrap();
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
async fn lists_cluster_deployments() {
    let state = state().await;
    let uri = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/cluster-deployments/");
    let (status, body) = call(&state, "GET", &uri).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 2);
    let deploy_one = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|item| item["id"] == json!("deploy-1"))
        .expect("deploy-1 is listed");
    assert_eq!(deploy_one["cluster_name"], json!("lab-cluster"));
    assert_eq!(
        deploy_one["cloud_control"]["deployment_id"],
        json!("deploy-1")
    );
    assert_eq!(deploy_one["network_spec_status"]["version"], json!(2));
}

#[tokio::test]
async fn reads_cluster_deployment_detail() {
    let state = state().await;
    let (status, body) = call(&state, "GET", "/api/v1/cluster-deployments/deploy-1/").await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], "deploy-1");
    assert_eq!(body["status"], "provisioning");
    assert_eq!(body["network_evidence_status"], "missing");
}

#[tokio::test]
async fn derives_deployment_progress_on_the_server() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "GET",
        "/api/v1/cluster-deployments/deploy-1/progress/",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["deployment_id"], "deploy-1");
    assert_eq!(body["status"], "running");
    assert_eq!(body["percent"], 13);
    assert_eq!(body["current_stage"], "eph-control-plane");
    assert_eq!(body["stages"].as_array().unwrap().len(), 8);
    assert_eq!(body["stages"][0]["status"], "succeeded");
    assert_eq!(body["stages"][1]["status"], "running");
    assert_eq!(
        body["stages"][1]["commands"][0]["command_type"],
        "eph.controlstack.apply"
    );
}

#[tokio::test]
async fn reports_checked_machines_when_evidence_is_current() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        "/api/v1/cluster-deployments/deploy-2/network/evidence/verify/",
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "current");
    assert_eq!(body["checked_machines"], 1);
}

#[tokio::test]
async fn reports_missing_network_evidence() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        "/api/v1/cluster-deployments/deploy-1/network/evidence/verify/",
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["status"], "missing");
}

#[tokio::test]
async fn rejects_a_worker_provisioning_block_without_sriov_pools() {
    let state = state().await;
    let uri = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/cluster-deployments/");
    let payload = serde_json::json!({
        "eph_node_id": NODE,
        "cluster_spec": {
            "cluster_name": "lab-cluster",
            "kubernetes_version": "1.30.2",
            "image_url": "https://images.example.test/ubuntu-24.04.qcow2",
            "control_plane_replicas": 1,
            "worker_replicas": 1,
            "worker_provisioning": {"sriov_device_plugin": {}},
        },
    });
    let request = Request::builder()
        .method("POST")
        .uri(&uri)
        .header("x-session-token", SESSION)
        .header("content-type", "application/json")
        .header("idempotency-key", "cluster-plan-bad-sriov")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["error"]["code"], "INVALID_CLUSTER_SPEC");
    assert_eq!(
        body["error"]["message"],
        "SRIOV_DEVICE_PLUGIN_POOLS_REQUIRED"
    );
}

#[tokio::test]
async fn rejects_a_cluster_spec_without_a_published_boot_image() {
    let state = state().await;
    let uri = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/cluster-deployments/");
    let payload = serde_json::json!({
        "eph_node_id": NODE,
        "cluster_spec": {
            "cluster_name": "lab-cluster",
            "kubernetes_version": "1.30.2",
            "control_plane_replicas": 1,
            "worker_replicas": 0,
        },
    });
    let request = Request::builder()
        .method("POST")
        .uri(&uri)
        .header("x-session-token", SESSION)
        .header("content-type", "application/json")
        .header("idempotency-key", "cluster-plan-no-image")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["error"]["code"], "INVALID_CLUSTER_SPEC");
    assert_eq!(
        body["error"]["message"],
        "image_url must be a published http or https boot image URL without credentials."
    );
}

#[tokio::test]
async fn creates_a_cluster_deployment_with_an_idempotency_key() {
    let state = state().await;
    let uri = format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/cluster-deployments/");
    let payload = serde_json::json!({
        "eph_node_id": NODE,
        "cluster_spec": {"cluster_name": "lab-cluster", "kubernetes_version": "1.30.2", "image_url": "https://images.example.test/ubuntu-24.04.qcow2", "control_plane_replicas": 1, "worker_replicas": 0},
    });
    let request = Request::builder()
        .method("POST")
        .uri(&uri)
        .header("x-session-token", SESSION)
        .header("content-type", "application/json")
        .header("idempotency-key", "cluster-plan-1")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE, "{body}");
    assert_eq!(body["error"]["code"], "CLOUD_CONTROL_NOT_CONFIGURED");

    let request = Request::builder()
        .method("POST")
        .uri(&uri)
        .header("x-session-token", SESSION)
        .header("content-type", "application/json")
        .header("idempotency-key", "cluster-plan-1")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["error"]["code"], "CLOUD_CONTROL_NOT_CONFIGURED");
}

#[tokio::test]
async fn tenant_admin_cannot_deploy_into_another_tenants_project() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    let foreign_project = "44444444-4444-4444-4444-444444444444";
    let foreign_node = "55555555-5555-5555-5555-555555555555";
    sqlx::query("INSERT INTO core_tenant (id, name, slug, created_at) VALUES ('tenant-other', 'Other', 'other', datetime('now'))")
        .execute(pool).await.unwrap();
    sqlx::query("INSERT INTO core_project (id, tenant_id, name, slug, created_at) VALUES (?, 'tenant-other', 'Elsewhere', 'elsewhere', datetime('now'))")
        .bind(foreign_project).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) VALUES ('pm-foreign', ?, 1, 'editor', datetime('now'))")
        .bind(foreign_project).execute(pool).await.unwrap();
    sqlx::query("INSERT INTO core_agentnode (id, tenant_id, project_id, name, node_type, status, last_seen_at, created_at, updated_at) VALUES (?, 'tenant-other', ?, 'eph-other', 'eph_node', 'online', datetime('now'), datetime('now'), datetime('now'))")
        .bind(foreign_node).bind(foreign_project).execute(pool).await.unwrap();
    let uri = format!("/api/v1/tenants/{TENANT}/projects/{foreign_project}/cluster-deployments/");
    let payload = serde_json::json!({
        "eph_node_id": foreign_node,
        "cluster_spec": {"cluster_name": "lab-cluster", "kubernetes_version": "1.30.2", "image_url": "https://images.example.test/ubuntu-24.04.qcow2", "control_plane_replicas": 1, "worker_replicas": 0},
    });
    let request = Request::builder()
        .method("POST")
        .uri(&uri)
        .header("x-session-token", SESSION)
        .header("content-type", "application/json")
        .header("idempotency-key", "cross-tenant-deployment")
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::FORBIDDEN);
    let body: Value = serde_json::from_slice(
        &axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
            .await
            .unwrap(),
    )
    .unwrap();
    assert_eq!(body["error"]["code"], "PROJECT_EDITOR_REQUIRED");
}
