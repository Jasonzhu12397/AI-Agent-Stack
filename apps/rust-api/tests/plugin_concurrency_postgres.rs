//! PostgreSQL proof that plugin admission serialises across two connections.
//!
//! Run only when `DATABASE_URL` points at PostgreSQL, matching the external
//! integration workflow. Two independent pools represent two API replicas.

use ai_agent_stack_api::plugin_concurrency::{acquire, Lease};
use sqlx::AnyPool;

fn database_url() -> Option<String> {
    let url = std::env::var("DATABASE_URL").ok()?;
    url.starts_with("postgres").then_some(url)
}

async fn create_schema(url: &str, schema: &str) {
    sqlx::any::install_default_drivers();
    let admin = AnyPool::connect(url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("CREATE SCHEMA {schema}")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}

async fn schema_pool(url: &str, schema: &str) -> AnyPool {
    sqlx::any::install_default_drivers();
    let separator = if url.contains('?') { '&' } else { '?' };
    let scoped = format!("{url}{separator}options=-c%20search_path%3D{schema}");
    AnyPool::connect(&scoped).await.unwrap()
}

async fn create_tables(pool: &AnyPool) {
    for statement in [
        "CREATE TABLE core_pluginconcurrency (\
         plugin_id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, updated_at TIMESTAMPTZ NOT NULL)",
        "CREATE TABLE core_plugincapacitylease (\
         lease_id TEXT PRIMARY KEY, plugin_id TEXT NOT NULL, expires_at TIMESTAMPTZ NOT NULL, \
         created_at TIMESTAMPTZ NOT NULL)",
    ] {
        sqlx::query(statement).execute(pool).await.unwrap();
    }
}

#[tokio::test]
async fn two_replicas_share_one_plugin_limit() {
    let Some(url) = database_url() else {
        return;
    };
    let schema = format!("plugin_concurrency_{}", uuid::Uuid::new_v4().simple());
    create_schema(&url, &schema).await;
    let replica_a = schema_pool(&url, &schema).await;
    let replica_b = schema_pool(&url, &schema).await;
    create_tables(&replica_a).await;

    let first: Lease = acquire(&replica_a, true, "tenant", "plugin", 1, 60)
        .await
        .unwrap()
        .expect("first replica takes the only slot");
    assert!(acquire(&replica_b, true, "tenant", "plugin", 1, 60)
        .await
        .unwrap()
        .is_none());
    first.release().await.unwrap();
    assert!(acquire(&replica_b, true, "tenant", "plugin", 1, 60)
        .await
        .unwrap()
        .is_some());
}
