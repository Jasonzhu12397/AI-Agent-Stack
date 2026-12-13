use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::proxy::AppState;

fn sqlite_url(prefix: &str) -> (std::path::PathBuf, String) {
    let path = std::env::temp_dir().join(format!("{prefix}-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    (path, url)
}

#[tokio::test]
async fn startup_records_every_migration_and_is_idempotent() {
    let (_path, url) = sqlite_url("rust-schema-startup");
    let state = AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        url,
        Some("local-only-change-before-production".into()),
    ))
    .unwrap();
    state.migrate_identity().await.unwrap();
    let pool = state.identity_pool.as_ref().unwrap();
    let tables: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name IN ('core_tenant', 'core_task', 'core_agentrun', 'core_tenanttokenusage')",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(tables, 4);
    // Remote provider VMs are out of scope: bare metal through Metal3/Ironic
    // and KubeVirt workloads in the target cluster are the only compute paths.
    let cloud_vm: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = 'core_cloudvminstance'",
    )
    .fetch_one(pool)
    .await
    .unwrap();
    assert_eq!(cloud_vm, 0);
    let ledger: Vec<(String, String)> =
        sqlx::query_as("SELECT version, status FROM rust_schema_migrations ORDER BY version")
            .fetch_all(pool)
            .await
            .unwrap();
    assert_eq!(
        ledger.iter().map(|row| row.0.as_str()).collect::<Vec<_>>(),
        vec![
            "0001_rust_sessions",
            "0002_platform_identity",
            "0003_platform_user_profiles",
            "0004_platform_schema",
            "0006_admin_grants",
            "0007_login_throttle",
            "0008_admin_least_privilege",
            "0009_inbox_notifications",
            "0010_external_agents",
            "0011_external_agent_tasks",
            "0012_chat_external_agent",
            "0013_scheduled_external_agent",
            "0014_workload_pools",
            "0015_agent_telemetry",
            "0016_drop_cloud_vm",
            "0017_project_template",
            "0018_workflow_webhooks",
            "0019_workflow_schedules",
            "0020_workflow_run_logs",
            "0021_external_agent_routing",
            "0022_subscription_plan_changes",
            "0023_billing_tax_and_dunning",
            "0024_invoice_snapshot",
            "0025_refund_tax_split",
            "0026_node_bundles",
            "0027_gate_mutating_commands",
            "0028_external_agent_mcp",
            "0029_agent_node_bundle_digests",
            "0030_capability_approvals",
            "0031_capability_approval_arguments",
            "0032_mcp_security",
            "0033_plugin_concurrency",
            "0034_coding_workbench",
            "0035_coding_review_and_retry",
            "0037_oidc_login",
            "0038_tenant_invitations",
            "0039_service_identities",
            "0040_capability_policies",
        ]
    );
    assert!(ledger.iter().all(|row| row.1 == "applied"));
    state.migrate_identity().await.unwrap();
}

#[tokio::test]
async fn startup_refuses_partial_business_schema() {
    let (_path, url) = sqlite_url("rust-schema-partial");
    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    sqlx::query("CREATE TABLE core_tenant (id TEXT PRIMARY KEY)")
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let state = AppState::new(Config::for_test(
        "127.0.0.1:0".into(),
        url,
        Some("local-only-change-before-production".into()),
    ))
    .unwrap();
    let error = state.migrate_identity().await.unwrap_err();
    assert!(error.starts_with("SCHEMA_BASELINE_PARTIAL"), "{error}");
}
