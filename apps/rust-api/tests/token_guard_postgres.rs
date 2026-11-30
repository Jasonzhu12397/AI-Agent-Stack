//! Confirms token reservation serialization and budget enforcement on the
//! PostgreSQL backend the platform ships in production.

use ai_agent_stack_api::token_guard::{reserve, ReservationRequest};
use sqlx::{AnyPool, Row};

fn database_url() -> Option<String> {
    let url = std::env::var("DATABASE_URL").ok()?;
    if !url.starts_with("postgres") {
        return None;
    }
    Some(url)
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
    let scoped = format!("{url}{separator}options=-c%20search_path%3D{schema}");
    AnyPool::connect(&scoped).await.unwrap()
}

async fn create_tables(pool: &AnyPool) {
    for statement in [
        "CREATE TABLE core_tenanttokenbudget (\
         tenant_id UUID NOT NULL UNIQUE, daily_limit BIGINT NOT NULL, monthly_limit BIGINT NOT NULL, \
         created_at TIMESTAMPTZ NOT NULL, updated_at TIMESTAMPTZ NOT NULL)",
        "CREATE TABLE core_tenanttokenusage (\
         id UUID PRIMARY KEY, idempotency_key TEXT NOT NULL, status VARCHAR(16) NOT NULL, \
         reserved_tokens BIGINT NOT NULL DEFAULT 0, consumed_tokens BIGINT NOT NULL DEFAULT 0, \
         expires_at TIMESTAMPTZ, settled_at TIMESTAMPTZ, created_at TIMESTAMPTZ NOT NULL, \
         updated_at TIMESTAMPTZ NOT NULL, agent_run_id UUID, task_id UUID, tenant_id UUID NOT NULL, \
         workflow_run_id UUID, scope_ref VARCHAR(160))",
    ] {
        sqlx::query(statement).execute(pool).await.unwrap();
    }
}

const TENANT: &str = "11111111-1111-1111-1111-111111111111";
const TASK: &str = "22222222-2222-2222-2222-222222222222";
const RUN: &str = "33333333-3333-3333-3333-333333333333";

#[tokio::test]
async fn reserves_tokens_and_enforces_budget_on_postgres() {
    let Some(url) = database_url() else {
        return;
    };
    let schema = format!("token_guard_{}", uuid::Uuid::new_v4().simple());
    let pool = schema_pool(&url, &schema).await;
    create_tables(&pool).await;

    let first = reserve(
        &pool,
        true,
        ReservationRequest {
            tenant_id: TENANT,
            task_id: TASK,
            agent_run_id: Some(RUN),
            workflow_run_id: None,
            run_id: RUN,
            step: "planner",
            lease_token: "lease-a",
            requested_tokens: 50,
        },
    )
    .await
    .unwrap();
    assert_eq!(first.reserved_tokens, 50);

    let row = sqlx::query(
        "SELECT status, CAST(reserved_tokens AS BIGINT) AS reserved_tokens \
         FROM core_tenanttokenusage WHERE id = ?::uuid",
    )
    .bind(&first.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.try_get::<String, _>("status").unwrap(), "reserved");
    assert_eq!(row.try_get::<i64, _>("reserved_tokens").unwrap(), 50);

    let replay = reserve(
        &pool,
        true,
        ReservationRequest {
            tenant_id: TENANT,
            task_id: TASK,
            agent_run_id: Some(RUN),
            workflow_run_id: None,
            run_id: RUN,
            step: "planner",
            lease_token: "lease-a",
            requested_tokens: 50,
        },
    )
    .await
    .unwrap();
    assert_eq!(replay.id, first.id);

    let changed = reserve(
        &pool,
        true,
        ReservationRequest {
            tenant_id: TENANT,
            task_id: TASK,
            agent_run_id: Some(RUN),
            workflow_run_id: None,
            run_id: RUN,
            step: "planner",
            lease_token: "lease-a",
            requested_tokens: 60,
        },
    )
    .await;
    assert!(changed
        .err()
        .unwrap_or_default()
        .contains("reservation amount changed"));

    sqlx::query(
        "UPDATE core_tenanttokenbudget SET daily_limit = 60, monthly_limit = 60 \
         WHERE CAST(tenant_id AS TEXT) = ?",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();

    let over_budget = reserve(
        &pool,
        true,
        ReservationRequest {
            tenant_id: TENANT,
            task_id: TASK,
            agent_run_id: Some(RUN),
            workflow_run_id: None,
            run_id: RUN,
            step: "writer",
            lease_token: "lease-b",
            requested_tokens: 20,
        },
    )
    .await;
    assert!(over_budget
        .err()
        .unwrap_or_default()
        .contains("TENANT_TOKEN_BUDGET_EXCEEDED"));

    let second = reserve(
        &pool,
        true,
        ReservationRequest {
            tenant_id: TENANT,
            task_id: TASK,
            agent_run_id: Some(RUN),
            workflow_run_id: None,
            run_id: RUN,
            step: "summary",
            lease_token: "lease-c",
            requested_tokens: 10,
        },
    )
    .await
    .unwrap();
    assert_ne!(second.id, first.id);

    pool.close().await;
    let admin = AnyPool::connect(&url).await.unwrap();
    sqlx::query(sqlx::AssertSqlSafe(format!("DROP SCHEMA {schema} CASCADE")))
        .execute(&admin)
        .await
        .unwrap();
    admin.close().await;
}
