use ai_agent_stack_api::workflow_logs::append;
use sqlx::AnyPool;

fn database_url() -> Option<String> {
    let url = std::env::var("DATABASE_URL").ok()?;
    url.starts_with("postgres").then_some(url)
}

async fn schema_pool(url: &str, schema: &str) -> AnyPool {
    sqlx::any::install_default_drivers();
    let admin = AnyPool::connect(url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
    let separator = if url.contains('?') { '&' } else { '?' };
    AnyPool::connect(&format!(
        "{url}{separator}options=-c%20search_path%3D{schema}"
    ))
    .await
    .unwrap()
}

#[tokio::test]
async fn a_postgres_run_log_gets_a_real_timestamp() {
    let Some(url) = database_url() else {
        return;
    };
    let schema = format!("workflow_logs_{}", uuid::Uuid::new_v4().simple());
    let pool = schema_pool(&url, &schema).await;
    sqlx::query(
        "CREATE TABLE core_workflowrunlog (\
         id TEXT PRIMARY KEY, workflow_run_id TEXT NOT NULL, level TEXT NOT NULL, \
         message TEXT NOT NULL, node_id TEXT NULL, metadata TEXT NOT NULL, \
         created_at TIMESTAMP NOT NULL)",
    )
    .execute(&pool)
    .await
    .unwrap();

    append(
        &pool,
        "run-1",
        "info",
        "node started",
        Some("start"),
        serde_json::json!({"stage": 1}),
    )
    .await;

    let created: Option<String> = sqlx::query_scalar(
        "SELECT CAST(created_at AS TEXT) FROM core_workflowrunlog WHERE workflow_run_id = 'run-1'",
    )
    .fetch_optional(&pool)
    .await
    .unwrap();
    assert!(created.is_some(), "the log row must exist with a timestamp");

    pool.close().await;
    let admin = AnyPool::connect(&url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}
