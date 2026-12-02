use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::proxy::AppState;
use ai_agent_stack_api::settings_api::work_mode_limits;

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-workmode-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    let config = Config::for_test("127.0.0.1:0".into(), url, None);
    let state = AppState::new(config).unwrap();
    state.migrate_identity().await.unwrap();
    let pool = state.identity_pool.clone().expect("pool");
    sqlx::query("INSERT INTO core_tenant (id, name, slug, created_at) VALUES ('wm-tenant', 'Work Mode', 'wm-tenant', datetime('now'))")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_project (id, name, slug, created_at, tenant_id) VALUES ('wm-project', 'Work Mode', 'wm-project', datetime('now'), 'wm-tenant')")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_tenantsetting (id, \"values\", updated_at, tenant_id, section, updated_by_id) VALUES ('ts-1', '{\"execution_timeout_seconds\":120}', datetime('now'), 'wm-tenant', 'work-mode', NULL)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_projectsetting (id, \"values\", updated_at, tenant_id, project_id, section, updated_by_id) VALUES ('ps-1', '{\"execution_timeout_seconds\":45,\"max_concurrency\":2}', datetime('now'), 'wm-tenant', 'wm-project', 'work-mode', NULL)")
        .execute(&pool)
        .await
        .unwrap();
    state
}

#[tokio::test]
async fn project_settings_win_over_the_tenant_default() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    let limits = work_mode_limits(pool, "wm-tenant", "wm-project")
        .await
        .unwrap();
    assert_eq!(limits.execution_timeout_seconds, 45);
    assert_eq!(limits.run_parallelism, 2);
    assert!(limits.confirm_destructive);
}

#[tokio::test]
async fn missing_rows_fall_back_to_the_defaults() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    let limits = work_mode_limits(pool, "wm-tenant", "no-such-project")
        .await
        .unwrap();
    assert_eq!(limits.execution_timeout_seconds, 120);
    assert_eq!(limits.run_parallelism, 4);
}
