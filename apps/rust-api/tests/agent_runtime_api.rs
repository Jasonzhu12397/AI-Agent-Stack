use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const NODE: &str = "11111111111111111111111111111111";
const COMMAND: &str = "22222222222222222222222222222222";
const LEASE: &str = "33333333333333333333333333333333";
const TOKEN: &str = "runtime-node-token";

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-runtime-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    for statement in [

        "CREATE TABLE platform_users (id INTEGER PRIMARY KEY, username VARCHAR(150) NOT NULL UNIQUE, email VARCHAR(254) NOT NULL DEFAULT '', is_staff INTEGER NOT NULL DEFAULT 0, is_active INTEGER NOT NULL DEFAULT 1)",

        "CREATE TABLE platform_credentials (user_id INTEGER NOT NULL, credential_type VARCHAR(32) NOT NULL, credential_hash TEXT NOT NULL, PRIMARY KEY (user_id, credential_type))",

        "CREATE TABLE rust_sessions (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, expires_at DATETIME NOT NULL, created_at DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE platform_session_activity (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, created_at DATETIME NOT NULL, last_activity DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE core_agentnode (id TEXT PRIMARY KEY, name VARCHAR(120) NOT NULL, node_type VARCHAR(24) NOT NULL, cluster_name VARCHAR(120) NOT NULL, agent_version VARCHAR(40) NOT NULL, capabilities TEXT NOT NULL, node_bundle_digests TEXT NOT NULL DEFAULT '[]', labels TEXT, credential_hash VARCHAR(64) NOT NULL, status VARCHAR(16) NOT NULL, last_seen_at DATETIME, last_seen_ip VARCHAR(39), revoked_at DATETIME, client_certificate_fingerprint TEXT, client_certificate_bound_at DATETIME, client_certificate_revoked_at DATETIME, tenant_id TEXT, project_id TEXT, created_by_id INTEGER, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_project (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL)",
        "CREATE TABLE core_projectmembership (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_tenantmembership (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_auditevent (id TEXT PRIMARY KEY, tenant_id TEXT, project_id TEXT, actor_id INTEGER, event_type VARCHAR(64) NOT NULL, resource_type VARCHAR(64) NOT NULL, resource_id TEXT, outcome VARCHAR(16) NOT NULL, request_id VARCHAR(64) NOT NULL, remote_addr VARCHAR(39), user_agent TEXT NOT NULL, metadata TEXT NOT NULL, previous_hash VARCHAR(64), event_hash VARCHAR(64) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_agentmachine (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, agent_node_id TEXT NOT NULL, vendor VARCHAR(256) NOT NULL, product_name VARCHAR(256) NOT NULL, system_uuid VARCHAR(128) NOT NULL, identity_material TEXT NOT NULL, identity_fingerprint VARCHAR(64) NOT NULL, identity_status VARCHAR(16) NOT NULL, identity_conflicts TEXT NOT NULL, hardware_inventory TEXT NOT NULL, inventory_source VARCHAR(48) NOT NULL, inventory_revision INTEGER NOT NULL, observed_at DATETIME, bmc_credential_ref VARCHAR(160) NOT NULL, bmc_endpoint VARCHAR(500) NOT NULL, bmc_trust_bundle_ref VARCHAR(160) NOT NULL, bmc_tls_verify BOOLEAN NOT NULL, bmc_configured_at DATETIME, bmc_identity_evidence TEXT NOT NULL, bmh_name VARCHAR(253) NOT NULL, capi_machine_name VARCHAR(253) NOT NULL, kubernetes_node_name VARCHAR(253) NOT NULL, lifecycle_state VARCHAR(32) NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_clusterdeployment (id TEXT PRIMARY KEY, cluster_name VARCHAR(63) NOT NULL, spec TEXT NOT NULL, plan_result TEXT, status VARCHAR(32) NOT NULL, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, target_node_id TEXT, requested_by_id INTEGER NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_inboxnotification (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT, user_id INTEGER NOT NULL, kind VARCHAR(40) NOT NULL, title VARCHAR(200) NOT NULL, body TEXT NOT NULL, link TEXT NOT NULL, read_at DATETIME, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_nodebundle (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL)",
        "CREATE TABLE core_agentcommand (id TEXT PRIMARY KEY, command_type VARCHAR(64) NOT NULL, payload TEXT NOT NULL, status VARCHAR(24) NOT NULL, idempotency_key VARCHAR(128) NOT NULL, lease_token VARCHAR(32), lease_expires_at DATETIME, result TEXT, error TEXT, attempts INTEGER NOT NULL, max_attempts INTEGER NOT NULL, plan_hash VARCHAR(64) NOT NULL, approved_plan_hash VARCHAR(64) NOT NULL, approved_at DATETIME, approved_by_id INTEGER, started_at DATETIME, finished_at DATETIME, deployment_id TEXT, node_id TEXT, tenant_id TEXT, project_id TEXT, requested_by_id INTEGER, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (1, 'alice', 'alice@example.com', 0, 1)")
        .execute(&pool).await.unwrap();
    let hash = hex::encode(Sha256::digest(TOKEN.as_bytes()));
    sqlx::query("INSERT INTO core_agentnode (id, name, node_type, cluster_name, agent_version, capabilities, credential_hash, status, tenant_id, project_id, created_at, updated_at) VALUES (?, 'node-a', 'target_cluster', 'lab', '1.0.0', '[\"exec\",\"observe\"]', ?, 'online', 'tenant', 'project', datetime('now'), datetime('now'))")
        .bind(NODE).bind(hash).execute(&pool).await.unwrap();
    sqlx::query(r#"INSERT INTO core_agentmachine (id, tenant_id, project_id, agent_node_id, vendor, product_name, system_uuid, identity_material, identity_fingerprint, identity_status, identity_conflicts, hardware_inventory, inventory_source, inventory_revision, bmc_credential_ref, bmc_endpoint, bmc_trust_bundle_ref, bmc_tls_verify, bmc_identity_evidence, bmh_name, capi_machine_name, kubernetes_node_name, lifecycle_state, created_at, updated_at) VALUES ('machine-1', 'tenant', 'project', ?, 'Dell', 'R750', 'uuid-1', '{}', '', 'verified', '[]', '{"cpu": 2}', 'agent_report', 3, 'bmc-cred', 'https://bmc.example.com', '', 1, '{}', 'bmh-1', '', '', 'commissioned', datetime('now'), datetime('now'))"#)
        .bind(NODE).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_clusterdeployment (id, cluster_name, spec, status, tenant_id, project_id, target_node_id, requested_by_id, created_at, updated_at) VALUES ('66666666666666666666666666666666', 'lab', '{\"kubernetes\": {\"directory\": \"/var/lib/etcd/backups\", \"keep_count\": 8}}', 'succeeded', 'tenant', 'project', ?, 1, datetime('now'), datetime('now'))")
        .bind(NODE).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_agentcommand (id, command_type, payload, status, idempotency_key, plan_hash, approved_plan_hash, lease_token, lease_expires_at, attempts, max_attempts, created_at, updated_at, node_id, tenant_id, project_id, requested_by_id, deployment_id) VALUES (?, 'cluster.scale', '{\"target_cluster_name\": \"lab\", \"desired_workers\": 3, \"execution_mode\": \"execute\", \"machine_deployment\": \"md-0\"}', 'running', 'key-1', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa', ?, datetime('now', '+5 minutes'), 1, 3, datetime('now'), datetime('now'), ?, 'tenant', 'project', 1, '66666666666666666666666666666666')")
         .bind(COMMAND).bind(LEASE).bind(NODE).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_agentcommand (id, command_type, payload, status, idempotency_key, plan_hash, approved_plan_hash, attempts, max_attempts, created_at, updated_at, node_id, tenant_id, project_id, requested_by_id) VALUES ('44444444444444444444444444444444', 'cluster.observe', '{}', 'queued', 'key-2', '', '', 0, 3, datetime('now'), datetime('now'), ?, 'tenant', 'project', 1)")
        .bind(NODE).execute(&pool).await.unwrap();
    sqlx::query(r#"INSERT INTO core_agentcommand (id, command_type, payload, status, idempotency_key, plan_hash, approved_plan_hash, attempts, max_attempts, created_at, updated_at, node_id, tenant_id, project_id, requested_by_id) VALUES ('55555555555555555555555555555555', 'cluster.scale', '{"replicas":3}', 'waiting_approval', 'key-3', '70a2d11a46c7f689657269bbad9587111b8f38c00cddca74b550a2d0b803a0c9', '', 0, 3, datetime('now'), datetime('now'), ?, 'tenant', 'project', 2)"#)
        .bind(NODE).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_project (id, tenant_id) VALUES ('project', 'tenant')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES ('m1', 'tenant', 1, 'owner', datetime('now'))").execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (3, 'dave', 'dave@example.com', 0, 1)").execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES ('m3', 'tenant', 3, 'member', datetime('now'))").execute(&pool).await.unwrap();
    let outsider = session_token_hash("outsider-session");
    sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, 3, datetime('now', '+1 day'), CURRENT_TIMESTAMP)").bind(outsider).execute(&pool).await.unwrap();
    let session = session_token_hash("approver-session");
    sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, 1, datetime('now', '+1 day'), CURRENT_TIMESTAMP)").bind(session).execute(&pool).await.unwrap();
    pool.close().await;
    let config = Config::for_test("127.0.0.1:0".into(), url, Some("secret".to_string()));
    AppState::new(config).unwrap()
}

async fn post(
    state: &AppState,
    uri: &str,
    body: Value,
    lease: Option<&str>,
) -> (StatusCode, Value) {
    let mut request = Request::builder()
        .method("POST")
        .uri(uri)
        .header("authorization", format!("Bearer {TOKEN}"))
        .header("content-type", "application/json");
    if let Some(lease) = lease {
        request = request.header("x-agent-lease", lease);
    }
    let response = router(state.clone())
        .oneshot(request.body(Body::from(body.to_string())).unwrap())
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn accepts_heartbeat_and_rejects_bad_credentials() {
    let state = state().await;
    let (status, body) = post(
        &state,
        "/api/v1/agent-runtime/heartbeat/",
        json!({"node_id": NODE, "agent_version": "1.1.0", "capabilities": ["exec", "observe"]}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "online");
    let (status, _) = post(
        &state,
        "/api/v1/agent-runtime/heartbeat/",
        json!({"node_id": NODE}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/agent-runtime/heartbeat/")
        .header("authorization", "Bearer wrong")
        .header("content-type", "application/json")
        .body(Body::from(json!({"node_id": NODE}).to_string()))
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn renews_lease_and_records_terminal_result() {
    let state = state().await;
    let (status, body) = post(
        &state,
        &format!("/api/v1/agent-runtime/commands/{COMMAND}/lease/renew/"),
        json!({"node_id": NODE}),
        Some(LEASE),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"], COMMAND);

    let (status, body) = post(
        &state,
        &format!("/api/v1/agent-runtime/commands/{COMMAND}/result/"),
        json!({"node_id": NODE, "outcome": "succeeded", "result": {"scale_performed": true}}),
        Some(LEASE),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "COMMAND_RESULT_INVALID");

    let (status, body) = post(
        &state,
        &format!("/api/v1/agent-runtime/commands/{COMMAND}/result/"),
        json!({"node_id": NODE, "outcome": "succeeded", "result": {"cluster_name": "lab", "desired_workers": 3, "machine_deployment": "md-0", "scale_simulated": false, "scale_performed": true, "side_effects": true, "controller_status": {}, "controller_replicas": 3}}),
        Some(LEASE),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "succeeded");
    let backups: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_agentcommand WHERE command_type = 'cluster.kubernetes.backup.run'",
    )
    .fetch_one(state.identity_pool.as_ref().unwrap())
    .await
    .unwrap();
    assert_eq!(backups, 1);

    let pool = state.identity_pool.as_ref().unwrap();
    let database_url = state.config.database_url.clone().unwrap_or_default();
    let now = "2026-11-28 10:00:00";
    assert_eq!(
        ai_agent_stack_api::backup_queue::dispatch_hourly_backups(pool, &database_url, now)
            .await
            .unwrap(),
        1
    );
    assert_eq!(
        ai_agent_stack_api::backup_queue::dispatch_hourly_backups(pool, &database_url, now)
            .await
            .unwrap(),
        0
    );
    let backups: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_agentcommand WHERE command_type = 'cluster.kubernetes.backup.run'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(backups, 2);
    let heartbeats: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_auditevent WHERE event_type = 'cluster.etcd_backup.scheduler.run'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(heartbeats, 1);
    let metadata: String = sqlx::query_scalar(
        "SELECT CAST(metadata AS TEXT) FROM core_auditevent \
         WHERE event_type = 'cluster.etcd_backup.scheduler.run' LIMIT 1",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(metadata.contains("20261128T10"), "{metadata}");

    let (status, body) = post(
        &state,
        &format!("/api/v1/agent-runtime/commands/{COMMAND}/result/"),
        json!({"node_id": NODE, "outcome": "succeeded", "result": {"cluster_name": "lab", "desired_workers": 3, "machine_deployment": "md-0", "scale_simulated": false, "scale_performed": true, "side_effects": true, "controller_status": {}, "controller_replicas": 3}}),
        Some(LEASE),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "replay: {body}");
    assert_eq!(body["status"], "succeeded");
}

#[tokio::test]
async fn expires_approved_rollbacks_past_their_protection_horizon() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query(
        "INSERT INTO core_agentcommand (id, command_type, payload, status, idempotency_key, \
         plan_hash, approved_plan_hash, lease_token, attempts, max_attempts, approved_at, created_at, updated_at, \
         node_id, tenant_id, project_id, requested_by_id, deployment_id) \
         VALUES ('77777777777777777777777777777777', 'cluster.kubernetes.version.rollback', \
         '{\"snapshot_path\": \"/var/lib/etcd/backups/lab-20260101T010101Z.db\"}', \
         'queued', 'rb-key', '', '', NULL, 0, 3, datetime('now', '-2 days'), datetime('now'), \
         datetime('now'), ?, 'tenant', 'project', 1, '66666666666666666666666666666666')",
    )
    .bind(NODE)
    .execute(pool)
    .await
    .unwrap();
    let database_url = state.config.database_url.clone().unwrap_or_default();
    let now = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    assert_eq!(
        ai_agent_stack_api::backup_queue::release_expired_rollback_protection(
            pool,
            &database_url,
            &now
        )
        .await
        .unwrap(),
        1
    );
    let status: String = sqlx::query_scalar(
        "SELECT status FROM core_agentcommand WHERE id = '77777777777777777777777777777777'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(status, "expired");
    let released: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_auditevent \
         WHERE event_type = 'cluster.kubernetes.rollback.protection.released'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(released, 1);
    assert_eq!(
        ai_agent_stack_api::backup_queue::release_expired_rollback_protection(
            pool,
            &database_url,
            &now
        )
        .await
        .unwrap(),
        0
    );
}

#[tokio::test]
async fn applies_inspection_commands_to_machines_once() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query(
        "INSERT INTO core_agentcommand (id, command_type, payload, status, idempotency_key, \
         plan_hash, approved_plan_hash, lease_token, attempts, max_attempts, result, created_at, updated_at, finished_at, \
         node_id, tenant_id, project_id, requested_by_id, deployment_id) \
         VALUES ('inspect-1', 'metal3.host.inspect', '{}', 'succeeded', 'k', '', '', NULL, 1, 3, \
         '{\"output\":{\"hosts\":[{\"bmh_name\":\"bmh-1\",\"bmc_host\":\"bmc.example.com\", \
         \"pci_addresses\":[\"0000:3b:00.0\"],\"nics\":[{\"name\":\"eth0\",\"pci_address\":\"0000:3b:00.0\",\"mac\":\"aa:bb:cc:dd:ee:ff\"}]}]}}', \
         datetime('now'), datetime('now'), datetime('now'), ?, 'tenant', 'project', 1, NULL)",
    )
    .bind(NODE)
    .execute(pool)
    .await
    .unwrap();
    let report = ai_agent_stack_api::fleet_api::sync_fleet_inspections(pool, "tenant", "project")
        .await
        .unwrap();
    assert_eq!(report["applied_machines"], 1, "{report}");
    let inventory: String = sqlx::query_scalar(
        "SELECT hardware_inventory FROM core_agentmachine WHERE id = 'machine-1'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert!(inventory.contains("bmh_inspect_command_id"), "{inventory}");
    assert!(inventory.contains("bmh_inspect"), "{inventory}");
    let again = ai_agent_stack_api::fleet_api::sync_fleet_inspections(pool, "tenant", "project")
        .await
        .unwrap();
    assert_eq!(again["applied_machines"], 0, "{again}");
}

#[tokio::test]
async fn fences_eph_results_after_the_target_agent_took_ownership() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query("UPDATE core_agentnode SET node_type = 'eph_node' WHERE id = ?")
        .bind(NODE)
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("UPDATE core_clusterdeployment SET plan_result = '{\"dual_agent\": {\"pivot_executed\": true}}' WHERE id = '66666666666666666666666666666666'")
        .execute(pool)
        .await
        .unwrap();
    let (status, body) = post(
        &state,
        &format!("/api/v1/agent-runtime/commands/{COMMAND}/result/"),
        json!({"node_id": NODE, "outcome": "succeeded", "result": {"scale_performed": true}}),
        Some(LEASE),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "AGENT_CONTROL_OWNERSHIP_FENCED");
    let status: String = sqlx::query_scalar("SELECT status FROM core_agentcommand WHERE id = ?")
        .bind(COMMAND)
        .fetch_one(pool)
        .await
        .unwrap();
    assert_eq!(status, "failed");
}

#[tokio::test]
async fn polls_queued_command_and_issues_lease() {
    let state = state().await;
    let (status, body) = post(
        &state,
        "/api/v1/agent-runtime/commands/poll/",
        json!({"node_id": NODE}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["command"]["id"], "44444444444444444444444444444444");
    assert_eq!(body["command"]["command_type"], "cluster.observe");
    assert_eq!(body["command"]["attempt"], 1);
    assert_eq!(body["command"]["lease_token"].as_str().unwrap().len(), 32);
}

#[tokio::test]
async fn delivers_the_bundle_digest_without_a_download_url() {
    let state = state().await;
    let pool = sqlx::AnyPool::connect(&state.config.database_url.clone().unwrap())
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_nodebundle (id, tenant_id, project_id) VALUES ('88888888888888888888888888888888', 'tenant', 'project')")
        .execute(&pool)
        .await
        .unwrap();
    let stale = "http://127.0.0.1:18080/api/v1/node-bundles/88888888888888888888888888888888/download/?expires=1&signature=deadbeef";
    sqlx::query("INSERT INTO core_agentcommand (id, command_type, payload, status, idempotency_key, plan_hash, approved_plan_hash, attempts, max_attempts, created_at, updated_at, node_id, tenant_id, project_id, requested_by_id) VALUES ('77777777777777777777777777777777', 'target.node_files.inspect', ?, 'queued', 'key-bundle', '', '', 0, 3, datetime('now', '-2 minutes'), datetime('now'), ?, 'tenant', 'project', 1)")
        .bind(json!({"bundle_id": "88888888888888888888888888888888", "bundle_url": stale, "bundle_sha256": "a".repeat(64), "manifest_name": "manifest.yaml"}).to_string())
        .bind(NODE)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let (status, body) = post(
        &state,
        "/api/v1/agent-runtime/commands/poll/",
        json!({"node_id": NODE}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["command"]["id"], "77777777777777777777777777777777");
    assert_eq!(
        body["command"]["payload"]["bundle_id"],
        "88888888888888888888888888888888"
    );
    assert!(body["command"]["payload"]["bundle_url"].is_null());
    assert!(body["command"]["payload"]["bundle_ticket_expires_at"].is_null());
}

#[tokio::test]
async fn notifies_the_other_administrators_when_approval_is_required() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap().clone();
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (9, 'owner-two', 'owner-two@example.com', 0, 1)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES ('m9', 'tenant', 9, 'admin', datetime('now'))")
        .execute(&pool)
        .await
        .unwrap();
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/agent-nodes/{NODE}/commands/"))
        .header(
            "cookie",
            "sessionid=approver-session; csrftoken=0123456789abcdef0123456789abcdef",
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        )
        .header("content-type", "application/json")
        .header("Idempotency-Key", "approval-notice-1")
        .body(Body::from(json!({
            "command_type": "target.node_files.execute",
            "payload": {"bundle_id": "88888888888888888888888888888888", "bundle_sha256": "a".repeat(64), "manifest_name": "manifest.yaml"}
        }).to_string()))
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
    let notice = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_inboxnotification WHERE user_id = 9 AND kind = 'agent.command.approval_requested'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(notice, 1);
}

#[tokio::test]
async fn approves_waiting_command_with_matching_plan_hash() {
    let state = state().await;
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/agent-commands/55555555555555555555555555555555/approve/")
        .header(
            "cookie",
            "sessionid=approver-session; csrftoken=0123456789abcdef0123456789abcdef",
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        )
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"plan_hash": "70a2d11a46c7f689657269bbad9587111b8f38c00cddca74b550a2d0b803a0c9"})
                .to_string(),
        ))
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "queued");
    assert_eq!(body["approved_at"].as_str().unwrap().len(), 19);
    let notice = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_inboxnotification WHERE user_id = 2 AND kind = 'agent.command.approved'",
    )
    .fetch_one(state.identity_pool.as_ref().unwrap())
    .await
    .unwrap();
    assert_eq!(notice, 1);
}

#[tokio::test]
async fn cancels_queued_commands_but_refuses_running_ones() {
    let state = state().await;
    for (command, expected) in [
        ("44444444444444444444444444444444", StatusCode::OK),
        (COMMAND, StatusCode::CONFLICT),
    ] {
        let request = Request::builder()
            .method("POST")
            .uri(format!("/api/v1/agent-commands/{command}/cancel/"))
            .header(
                "cookie",
                "sessionid=approver-session; csrftoken=0123456789abcdef0123456789abcdef",
            )
            .header(
                "x-csrftoken",
                format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
            )
            .header("content-type", "application/json")
            .body(Body::from("{}"))
            .unwrap();
        let response = router(state.clone()).oneshot(request).await.unwrap();
        let status = response.status();
        let bytes = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let body: Value = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(status, expected, "{body}");
        if expected == StatusCode::OK {
            assert_eq!(body["status"], "cancelled");
            assert!(body["finished_at"].as_str().unwrap().len() >= 19);
        }
    }
}

#[tokio::test]
async fn lists_commands_for_tenant_admin() {
    let state = state().await;
    let request = Request::builder()
        .method("GET")
        .uri(format!("/api/v1/agent-nodes/{NODE}/commands/"))
        .header(
            "cookie",
            "sessionid=approver-session; csrftoken=0123456789abcdef0123456789abcdef",
        )
        .body(Body::empty())
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 3);
    assert_eq!(body["results"][0]["node_id"], NODE);
}

#[tokio::test]
async fn lists_and_enrolls_agent_nodes() {
    let state = state().await;
    let request = Request::builder()
        .method("GET")
        .uri("/api/v1/tenants/tenant/projects/project/agent-nodes/")
        .header("cookie", "sessionid=approver-session")
        .body(Body::empty())
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 1);
    assert_eq!(body["results"][0]["status"], "online");

    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/tenants/tenant/projects/project/agent-nodes/")
        .header(
            "cookie",
            "sessionid=approver-session; csrftoken=0123456789abcdef0123456789abcdef",
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        )
        .header("content-type", "application/json")
        .body(Body::from(
            json!({"name": "node-b", "node_type": "eph_node", "cluster_name": "lab", "capabilities": ["exec"]})
                .to_string(),
        ))
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["name"], "node-b");
    assert_eq!(body["enrollment_token"].as_str().unwrap().len(), 64);
}

#[tokio::test]
async fn lists_project_commands_with_pagination() {
    let state = state().await;
    let request = Request::builder()
        .method("GET")
        .uri("/api/v1/tenants/tenant/projects/project/agent-commands/?limit=2&offset=0")
        .header("cookie", "sessionid=approver-session")
        .body(Body::empty())
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 3);
    assert_eq!(body["limit"], 2);
    assert_eq!(body["results"].as_array().unwrap().len(), 2);
}

async fn admin_post(state: &AppState, uri: &str) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri(uri)
        .header(
            "cookie",
            "sessionid=approver-session; csrftoken=0123456789abcdef0123456789abcdef",
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        )
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn blocks_credential_rotation_while_command_runs() {
    let state = state().await;
    let (status, body) = admin_post(
        &state,
        &format!("/api/v1/agent-nodes/{NODE}/credentials/rotate/"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

#[tokio::test]
async fn revokes_node_and_cancels_pending_commands() {
    let state = state().await;
    let (status, body) = admin_post(&state, &format!("/api/v1/agent-nodes/{NODE}/revoke/")).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["status"], "revoked");
    let (status, body) = admin_post(
        &state,
        &format!("/api/v1/agent-nodes/{NODE}/credentials/rotate/"),
    )
    .await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
}

async fn admin_request(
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
            "sessionid=approver-session; csrftoken=0123456789abcdef0123456789abcdef",
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        );
    let request = match body {
        Some(body) => builder
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn binds_and_revokes_client_certificate() {
    let state = state().await;
    let fingerprint = "a".repeat(64);
    let (status, body) = admin_request(
        &state,
        "PUT",
        &format!("/api/v1/agent-nodes/{NODE}/client-certificate/"),
        Some(json!({"fingerprint_sha256": fingerprint})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["client_certificate"]["status"], "active");
    assert_eq!(
        body["client_certificate"]["fingerprint_sha256"],
        fingerprint
    );

    let (status, body) = admin_request(
        &state,
        "DELETE",
        &format!("/api/v1/agent-nodes/{NODE}/client-certificate/"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["client_certificate"]["status"], "revoked");
}

async fn collect_network(state: &AppState) -> (StatusCode, Value) {
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/tenants/tenant/projects/project/fleet/network/collect/")
        .header(
            "cookie",
            "sessionid=approver-session; csrftoken=0123456789abcdef0123456789abcdef",
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        )
        .header("idempotency-key", "collect-1")
        .header("content-type", "application/json")
        .body(Body::from("{}"))
        .unwrap();
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn queues_fleet_network_collection_idempotently() {
    let state = state().await;
    let (status, body) = collect_network(&state).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["queued_count"], 1);
    let (status, body) = collect_network(&state).await;
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["queued_count"], 0);
    assert_eq!(body["skipped_count"], 1);
}

#[tokio::test]
async fn lists_fleet_machines_with_identity_and_lifecycle() {
    let state = state().await;
    let request = Request::builder()
        .method("GET")
        .uri("/api/v1/tenants/tenant/projects/project/fleet/machines/?limit=10")
        .header(
            "cookie",
            "sessionid=approver-session; csrftoken=0123456789abcdef0123456789abcdef",
        )
        .body(Body::empty())
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 1);
    assert_eq!(body["results"][0]["machine_id"], "machine-1");
    assert_eq!(body["results"][0]["identity"]["system_uuid"], "uuid-1");
    assert_eq!(body["results"][0]["lifecycle_targets"][0], "retired");
    assert_eq!(body["results"][0]["bmc_configured"], true);
}

async fn inventory(state: &AppState, payload: Value) -> (StatusCode, Value) {
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .method("POST")
                .uri("/api/v1/agent-runtime/inventory/")
                .header("authorization", format!("Bearer {TOKEN}"))
                .header("content-type", "application/json")
                .body(Body::from(payload.to_string()))
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    (status, serde_json::from_slice(&bytes).unwrap())
}

#[tokio::test]
async fn ingests_observed_inventory_and_reports_identity() {
    let state = state().await;
    let (status, body) = inventory(
        &state,
        json!({
            "node_id": NODE,
            "hardware_inventory": {
                "status": "observed",
                "system_identity": {
                    "sys_vendor": "Dell Inc.",
                    "product_name": "PowerEdge R750",
                    "product_uuid": "4c4c4544-0044-3510-8051-b4c04f4d4e31"
                },
                "nics": [{"name": "eno1"}]
            }
        }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["machine_id"], "machine-1");
    assert_eq!(body["agent_node_id"], NODE);
    assert_eq!(body["attestation"], "unverified_agent_report");
    assert_eq!(body["identity_status"], "conflict");
}

#[tokio::test]
async fn rejects_inventory_that_was_not_observed() {
    let state = state().await;
    let (status, body) = inventory(
        &state,
        json!({"node_id": NODE, "hardware_inventory": {"status": "stale"}}),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(
        body["error"]["message"],
        "Only observed hardware inventory can be ingested."
    );
}

#[tokio::test]
async fn rejects_inventory_larger_than_256_kib() {
    let state = state().await;
    let filler = "x".repeat(262145);
    let (status, body) = inventory(
        &state,
        json!({
            "node_id": NODE,
            "hardware_inventory": {"status": "observed", "filler": filler}
        }),
    )
    .await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{body}");
}

#[tokio::test]
async fn creates_node_commands_idempotently_and_rejects_forbidden_payloads() {
    let state = state().await;
    let create = |key: &str, body: Value| {
        Request::builder()
            .method("POST")
            .uri(format!("/api/v1/agent-nodes/{NODE}/commands/"))
            .header(
                "cookie",
                "sessionid=approver-session; csrftoken=0123456789abcdef0123456789abcdef",
            )
            .header(
                "x-csrftoken",
                format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
            )
            .header("content-type", "application/json")
            .header("Idempotency-Key", key)
            .body(Body::from(body.to_string()))
            .unwrap()
    };

    let response = router(state.clone())
        .oneshot(create(
            "command-create-1",
            json!({"command_type": "cluster.observe", "payload": {"scope": "all"}}),
        ))
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "queued");
    assert_eq!(body["command_type"], "cluster.observe");
    let created_id = body["id"].as_str().unwrap().to_string();

    let response = router(state.clone())
        .oneshot(create(
            "command-create-1",
            json!({"command_type": "cluster.observe", "payload": {"scope": "all"}}),
        ))
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["id"].as_str().unwrap(), created_id);

    let response = router(state.clone())
        .oneshot(create(
            "command-create-2",
            json!({"command_type": "cluster.observe", "payload": {"shell": "rm -rf /"}}),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = router(state.clone())
        .oneshot(create(
            "command-create-node-bundle-raw",
            json!({
                "command_type": "target.node_files.inspect",
                "payload": {"bundle_url": "http://127.0.0.1/bundle", "bundle_sha256": "a".repeat(64), "manifest": "manifest.yaml"}
            }),
        ))
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);

    let response = router(state.clone())
        .oneshot(create(
            "command-create-node-bundle",
            json!({
                "command_type": "target.node_files.inspect",
                "payload": {"bundle_url": "http://127.0.0.1/bundle", "bundle_sha256": "a".repeat(64), "manifest_name": "manifest.yaml"}
            }),
        ))
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "queued");

    let response = router(state.clone())
        .oneshot(create(
            "command-create-node-bundle-execute",
            json!({
                "command_type": "target.node_files.execute",
                "payload": {"bundle_url": "http://127.0.0.1/bundle", "bundle_sha256": "a".repeat(64), "manifest_name": "manifest.yaml", "auto_repair": true, "rollback_on_failure": true}
            }),
        ))
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "waiting_approval");

    let response = router(state.clone())
        .oneshot(create(
            "command-create-memory-import",
            json!({
                "command_type": "target.memory.import",
                "payload": {"lessons": {"version": 1, "fixes": []}}
            }),
        ))
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "waiting_approval");

    let response = router(state.clone())
        .oneshot(create(
            "command-create-3",
            json!({
                "command_type": "cluster.kubernetes.version.upgrade",
                "payload": {
                    "cluster_name": "lab",
                    "current_version": "v1.34.2",
                    "target_version": "v1.35.0",
                    "execution_mode": "simulation"
                }
            }),
        ))
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::ACCEPTED, "{body}");
    assert_eq!(body["status"], "waiting_approval");

    let response = router(state.clone())
        .oneshot(create(
            "command-create-4",
            json!({
                "command_type": "cluster.kubernetes.version.upgrade",
                "payload": {
                    "cluster_name": "lab",
                    "current_version": "v1.34.2",
                    "target_version": "v1.36.0",
                    "execution_mode": "simulation"
                }
            }),
        ))
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "VERSION_STEP_INVALID");
}

#[tokio::test]
async fn concurrent_polls_issue_one_lease_for_one_queued_command() {
    let state = state().await;
    let first = post(
        &state,
        "/api/v1/agent-runtime/commands/poll/",
        json!({"node_id": NODE}),
        None,
    );
    let second = post(
        &state,
        "/api/v1/agent-runtime/commands/poll/",
        json!({"node_id": NODE}),
        None,
    );
    let ((status_a, body_a), (status_b, body_b)) = tokio::join!(first, second);
    assert_eq!(status_a, StatusCode::OK, "{body_a}");
    assert_eq!(status_b, StatusCode::OK, "{body_b}");
    let issued = [&body_a, &body_b]
        .iter()
        .filter(|body| body.get("command").is_some_and(|value| !value.is_null()))
        .count();
    assert_eq!(issued, 1, "{body_a} {body_b}");
    let pool = state.identity_pool.as_ref().unwrap();
    let (attempts, status): (i64, String) = sqlx::query_as(
        "SELECT attempts, status FROM core_agentcommand WHERE id = '44444444444444444444444444444444'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(attempts, 1);
    assert_eq!(status, "running");
}

#[tokio::test]
async fn tenant_members_outside_the_project_cannot_list_its_commands() {
    let state = state().await;
    let request = Request::builder()
        .method("GET")
        .uri("/api/v1/tenants/tenant/projects/project/agent-commands/?limit=10")
        .header(
            "cookie",
            "sessionid=outsider-session; csrftoken=0123456789abcdef0123456789abcdef",
        )
        .body(Body::empty())
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::NOT_FOUND);
}

#[tokio::test]
async fn poll_skips_commands_outside_the_declared_capabilities() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query("UPDATE core_agentnode SET capabilities = '[\"cluster.scale\"]' WHERE id = ?")
        .bind(NODE)
        .execute(pool)
        .await
        .unwrap();
    let (status, body) = post(
        &state,
        "/api/v1/agent-runtime/commands/poll/",
        json!({"node_id": NODE, "capabilities": ["cluster.scale"]}),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["command"].is_null(), "{body}");
    let queued: String = sqlx::query_scalar(
        "SELECT status FROM core_agentcommand WHERE id = '44444444444444444444444444444444'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(queued, "queued");
}

#[tokio::test]
async fn heartbeat_records_the_bundle_digests_baked_into_the_image() {
    let state = state().await;
    let (status, body) = post(
        &state,
        "/api/v1/agent-runtime/heartbeat/",
        json!({
            "node_id": NODE,
            "agent_version": "eph-node-files-1.0.0",
            "capabilities": ["eph.node_files.execute"],
            "bundle_digests": ["a".repeat(64), "a".repeat(64)]
        }),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let stored: String =
        sqlx::query_scalar("SELECT node_bundle_digests FROM core_agentnode WHERE id = ?")
            .bind(NODE)
            .fetch_one(state.identity_pool.as_ref().unwrap())
            .await
            .unwrap();
    assert_eq!(stored, json!(["a".repeat(64)]).to_string());
}

#[tokio::test]
async fn refuses_a_bundle_digest_that_the_node_image_does_not_carry() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap().clone();
    sqlx::query("UPDATE core_agentnode SET node_bundle_digests = ? WHERE id = ?")
        .bind(json!(["b".repeat(64)]).to_string())
        .bind(NODE)
        .execute(&pool)
        .await
        .unwrap();
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/agent-nodes/{NODE}/commands/"))
        .header(
            "cookie",
            "sessionid=approver-session; csrftoken=0123456789abcdef0123456789abcdef",
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        )
        .header("content-type", "application/json")
        .header("Idempotency-Key", "image-bundle-guard-1")
        .body(Body::from(
            json!({
                "command_type": "target.node_files.execute",
                "payload": {
                    "bundle_id": "88888888888888888888888888888888",
                    "bundle_sha256": "a".repeat(64),
                    "manifest_name": "manifest.yaml"
                }
            })
            .to_string(),
        ))
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::CONFLICT);
    let text = axum::body::to_bytes(response.into_body(), 4096)
        .await
        .unwrap();
    assert!(String::from_utf8_lossy(&text).contains("NODE_BUNDLE_NOT_INSTALLED_ON_HOST"));
}

#[tokio::test]
async fn accepts_a_bundle_digest_reported_by_the_node_image() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap().clone();
    sqlx::query("UPDATE core_agentnode SET node_bundle_digests = ? WHERE id = ?")
        .bind(json!(["a".repeat(64)]).to_string())
        .bind(NODE)
        .execute(&pool)
        .await
        .unwrap();
    let request = Request::builder()
        .method("POST")
        .uri(format!("/api/v1/agent-nodes/{NODE}/commands/"))
        .header(
            "cookie",
            "sessionid=approver-session; csrftoken=0123456789abcdef0123456789abcdef",
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        )
        .header("content-type", "application/json")
        .header("Idempotency-Key", "image-bundle-guard-2")
        .body(Body::from(
            json!({
                "command_type": "target.node_files.execute",
                "payload": {
                    "bundle_id": "88888888888888888888888888888888",
                    "bundle_sha256": "a".repeat(64),
                    "manifest_name": "manifest.yaml"
                }
            })
            .to_string(),
        ))
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::ACCEPTED);
}

#[tokio::test]
async fn returns_the_latest_fabric_command_per_node_for_a_deployment() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    for (id, deployment, gate, created) in [
        ("88888888888888888888888888888888", "nf-old", 1, "-1 hour"),
        ("99999999999999999999999999999999", "nf-42", 1, "-2 minutes"),
        ("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", "nf-42", 0, "-1 minute"),
    ] {
        sqlx::query(
            "INSERT INTO core_agentcommand (id, command_type, payload, status, result, \
             idempotency_key, plan_hash, approved_plan_hash, attempts, max_attempts, \
             created_at, updated_at, finished_at, node_id, tenant_id, project_id, requested_by_id) \
             VALUES (?, 'target.network.fabric.status', ?, 'succeeded', ?, ?, '', '', 0, 3, \
             datetime('now', ?), datetime('now', ?), datetime('now'), ?, 'tenant', 'project', 1)",
        )
        .bind(id)
        .bind(format!(r#"{{"deployment_id":"{deployment}"}}"#))
        .bind(format!(
            r#"{{"network_fabric_deployment_id":"{deployment}","network_fabric_mode":"status","network_fabric_deployment_gate_ready":{gate},"network_fabric_addon_ready":true,"bgp_verified":{gate},"bgp_missing_peers":[],"bgp_sessions":[],"bgp_preflight":{{"checked":1,"reachable":["10.10.10.1"],"unreachable":[]}}}}"#
        ))
        .bind(id)
        .bind(created)
        .bind(created)
        .bind(NODE)
        .execute(pool)
        .await
        .unwrap();
    }

    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/tenants/tenant/projects/project/network-fabric/deployments/nf-42/")
                .header("cookie", "sessionid=approver-session")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["deployment_id"], "nf-42");
    assert_eq!(body["node_count"], 1);
    assert_eq!(body["nodes"][0]["node_name"], "node-a");
    assert_eq!(body["nodes"][0]["fabric"]["deployment_gate_ready"], false);
    assert_eq!(
        body["nodes"][0]["fabric"]["bgp_preflight"]["reachable"][0],
        "10.10.10.1"
    );
    assert!(body["nodes"][0]["switch_bgp"].is_null());
}

#[tokio::test]
async fn returns_switch_bgp_state_next_to_the_kubernetes_state() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    for (id, command_type, result, created) in [
        (
            "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb",
            "target.network.fabric.status",
            r#"{"network_fabric_deployment_id":"nf-42","network_fabric_mode":"status","network_fabric_deployment_gate_ready":true,"network_fabric_addon_ready":true,"bgp_verified":true,"bgp_missing_peers":[],"bgp_sessions":[]}"#,
            "-2 minutes",
        ),
        (
            "cccccccccccccccccccccccccccccccc",
            "target.network.fabric.switch.status",
            r#"{"switch_bgp_deployment_id":"nf-42","switch_bgp_mode":"status","switch_bgp_vendor":"sonic","switch_bgp_verified":true,"switch_bgp_gate_ready":true,"switch_bgp_missing_peers":[],"switch_bgp_sessions":[{"peer":"10.10.10.11","state":"Established"}]}"#,
            "-1 minute",
        ),
    ] {
        sqlx::query(
            "INSERT INTO core_agentcommand (id, command_type, payload, status, result, \
             idempotency_key, plan_hash, approved_plan_hash, attempts, max_attempts, \
             created_at, updated_at, finished_at, node_id, tenant_id, project_id, requested_by_id) \
             VALUES (?, ?, '{\"deployment_id\":\"nf-42\"}', 'succeeded', ?, ?, '', '', 0, 3, \
             datetime('now', ?), datetime('now', ?), datetime('now'), ?, 'tenant', 'project', 1)",
        )
        .bind(id)
        .bind(command_type)
        .bind(result)
        .bind(id)
        .bind(created)
        .bind(created)
        .bind(NODE)
        .execute(pool)
        .await
        .unwrap();
    }
    let response = router(state.clone())
        .oneshot(
            Request::builder()
                .method("GET")
                .uri("/api/v1/tenants/tenant/projects/project/network-fabric/deployments/nf-42/")
                .header("cookie", "sessionid=approver-session")
                .body(Body::empty())
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 65536)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["node_count"], 1);
    assert_eq!(body["nodes"][0]["fabric"]["deployment_gate_ready"], true);
    assert_eq!(body["nodes"][0]["switch_bgp"]["verified"], true);
    assert_eq!(body["nodes"][0]["switch_bgp"]["vendor"], "sonic");
}
