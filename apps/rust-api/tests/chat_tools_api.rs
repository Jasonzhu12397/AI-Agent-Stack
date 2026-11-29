use ai_agent_stack_api::chat_tools;
use serde_json::json;

const TENANT: &str = "11111111-1111-1111-1111-111111111111";
const PROJECT: &str = "22222222-2222-2222-2222-222222222222";
const THREAD: &str = "thread-1";
const EPH: &str = "33333333-3333-3333-3333-333333333333";
const TARGET: &str = "44444444-4444-4444-4444-444444444444";
const CLUSTER: &str = "55555555-5555-5555-5555-555555555555";

async fn pool() -> sqlx::AnyPool {
    let path =
        std::env::temp_dir().join(format!("rust-chat-tools-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE core_agentnode (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, name TEXT NOT NULL, node_type TEXT NOT NULL, status TEXT NOT NULL, cluster_name TEXT, agent_version TEXT, labels TEXT NOT NULL DEFAULT '{}', last_seen_at DATETIME, created_at DATETIME, updated_at DATETIME)",
        "CREATE TABLE core_agentcommand (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, node_id TEXT NOT NULL, requested_by_id INTEGER NOT NULL, command_type TEXT NOT NULL, payload TEXT NOT NULL, status TEXT NOT NULL, idempotency_key TEXT NOT NULL, plan_hash TEXT NOT NULL, approved_plan_hash TEXT NOT NULL, approved_at DATETIME, attempts INTEGER NOT NULL, max_attempts INTEGER NOT NULL, lease_token TEXT, lease_expires_at DATETIME, result TEXT, error TEXT, started_at DATETIME, finished_at DATETIME, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, UNIQUE(tenant_id, idempotency_key))",
        "CREATE TABLE core_clusterdeployment (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, eph_node_id TEXT NOT NULL, target_node_id TEXT, requested_by_id INTEGER NOT NULL, cluster_name TEXT NOT NULL, kubernetes_version TEXT NOT NULL, spec TEXT NOT NULL, plan_result TEXT NOT NULL, preflight_result TEXT NOT NULL, status TEXT NOT NULL, idempotency_key TEXT NOT NULL, error TEXT NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_infrastructurenetworkprofile (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, profile TEXT NOT NULL)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO core_agentnode (id, tenant_id, project_id, name, node_type, status, last_seen_at) VALUES (?, ?, ?, 'eph-1', 'eph_node', 'online', CURRENT_TIMESTAMP)")
        .bind(EPH).bind(TENANT).bind(PROJECT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_agentnode (id, tenant_id, project_id, name, node_type, status, last_seen_at) VALUES (?, ?, ?, 'runner-1', 'local_runner', 'online', CURRENT_TIMESTAMP)")
        .bind(TARGET).bind(TENANT).bind(PROJECT).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_agentnode (id, tenant_id, project_id, name, node_type, status, last_seen_at) VALUES (?, ?, ?, 'target-1', 'target_cluster', 'online', CURRENT_TIMESTAMP)")
        .bind(CLUSTER).bind(TENANT).bind(PROJECT).execute(&pool).await.unwrap();
    pool
}

#[tokio::test]
async fn lists_nodes_in_project_scope() {
    let pool = pool().await;
    let value = chat_tools::execute(
        &pool,
        TENANT,
        PROJECT,
        THREAD,
        1,
        "stack_list_nodes",
        &json!({"limit": 1}),
    )
    .await
    .unwrap();
    assert_eq!(value["count"], 1);
    assert_eq!(value["nodes"][0]["name"], "eph-1");
}

#[tokio::test]
async fn creates_approval_gated_commands_idempotently() {
    let pool = pool().await;
    let arguments =
        json!({"node_id": CLUSTER, "command_type": "cluster.scale", "payload": {"replicas": 5}});
    let first = chat_tools::execute(
        &pool,
        TENANT,
        PROJECT,
        THREAD,
        1,
        "stack_create_command",
        &arguments,
    )
    .await
    .unwrap();
    assert_eq!(first["created"], true);
    assert_eq!(first["command"]["status"], "waiting_approval");
    assert_eq!(first["command"]["requires_approval"], true);
    let second = chat_tools::execute(
        &pool,
        TENANT,
        PROJECT,
        THREAD,
        1,
        "stack_create_command",
        &arguments,
    )
    .await
    .unwrap();
    assert_eq!(second["created"], false);
    assert_eq!(second["command"]["id"], first["command"]["id"]);

    let rejected = chat_tools::execute(
        &pool,
        TENANT,
        PROJECT,
        THREAD,
        1,
        "stack_create_command",
        &json!({"node_id": CLUSTER, "command_type": "local.system_info"}),
    )
    .await
    .unwrap_err();
    assert_eq!(rejected.0, "COMMAND_NOT_ALLOWED_FOR_NODE");
}

#[tokio::test]
async fn plans_a_deployment_into_preflight_queue() {
    let pool = pool().await;
    let value = chat_tools::execute(
        &pool,
        TENANT,
        PROJECT,
        THREAD,
        1,
        "stack_plan_deployment",
        &json!({"cluster_name": "lab-a", "kubernetes_version": "v1.31.0"}),
    )
    .await
    .unwrap();
    assert_eq!(value["created"], true);
    assert_eq!(value["deployment"]["status"], "preflight_queued");
    let row: (String, String) =
        sqlx::query_as("SELECT status, cluster_name FROM core_clusterdeployment")
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(row, ("preflight_queued".to_string(), "lab-a".to_string()));
}
