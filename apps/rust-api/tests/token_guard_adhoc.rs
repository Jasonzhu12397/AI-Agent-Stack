use ai_agent_stack_api::token_guard::{
    release, reserve, reserve_adhoc, settle, AdHocRequest, ReservationRequest,
};

async fn pool() -> sqlx::AnyPool {
    sqlx::any::install_default_drivers();
    let path = std::env::temp_dir().join(format!(
        "rust-adhoc-budget-{}.sqlite3",
        uuid::Uuid::new_v4()
    ));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE core_tenanttokenbudget (id INTEGER PRIMARY KEY AUTOINCREMENT, tenant_id TEXT NOT NULL UNIQUE, daily_limit INTEGER NOT NULL, monthly_limit INTEGER NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_tenanttokenusage (id TEXT PRIMARY KEY, idempotency_key VARCHAR(160) NOT NULL, status VARCHAR(16) NOT NULL, reserved_tokens INTEGER NOT NULL, consumed_tokens INTEGER NOT NULL, expires_at DATETIME NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL, agent_run_id TEXT, task_id TEXT, tenant_id TEXT NOT NULL, workflow_run_id TEXT, settled_at DATETIME, scope_ref VARCHAR(160), UNIQUE(tenant_id, idempotency_key))",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO core_tenanttokenbudget (tenant_id, daily_limit, monthly_limit, created_at, updated_at) VALUES ('tenant', 150, 1000, datetime('now'), datetime('now'))")
        .execute(&pool).await.unwrap();
    pool
}

#[tokio::test]
async fn reserves_settles_and_replays_adhoc_budget_rows() {
    let pool = pool().await;
    let reservation = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "agent-chat:thread-1",
            idempotency_key: "agent-chat:thread-1:message-1",
            requested_tokens: 100,
        },
    )
    .await
    .unwrap();
    assert_eq!(reservation.reserved_tokens, 100);

    let replay = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "agent-chat:thread-1",
            idempotency_key: "agent-chat:thread-1:message-1",
            requested_tokens: 100,
        },
    )
    .await
    .unwrap();
    assert_eq!(replay.id, reservation.id);

    settle(&pool, &reservation, 80).await.unwrap();
    let status: String =
        sqlx::query_scalar("SELECT status FROM core_tenanttokenusage WHERE CAST(id AS TEXT) = ?")
            .bind(&reservation.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "settled");

    let second = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "rag-ingest:doc-1",
            idempotency_key: "rag-ingest:doc-1:0",
            requested_tokens: 60,
        },
    )
    .await
    .unwrap();
    release(&pool, &second).await.unwrap();

    let error = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "agent-chat:thread-1",
            idempotency_key: "agent-chat:thread-1:message-2",
            requested_tokens: 90,
        },
    )
    .await
    .unwrap_err();
    assert!(error.starts_with("TENANT_TOKEN_BUDGET_EXCEEDED"), "{error}");

    let wrong_scope = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "another-scope",
            idempotency_key: "agent-chat:thread-1:message-1",
            requested_tokens: 100,
        },
    )
    .await
    .unwrap_err();
    assert_eq!(
        wrong_scope,
        "Token reservation idempotency key belongs to another scope."
    );
}

#[tokio::test]
async fn concurrent_reservations_cannot_exceed_daily_budget() {
    let pool = pool().await;
    sqlx::query("UPDATE core_tenanttokenbudget SET daily_limit = 100, monthly_limit = 1000 WHERE tenant_id = 'tenant'")
        .execute(&pool)
        .await
        .unwrap();
    let first = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "agent-chat:thread-a",
            idempotency_key: "agent-chat:thread-a:message-1",
            requested_tokens: 80,
        },
    );
    let second = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "agent-chat:thread-b",
            idempotency_key: "agent-chat:thread-b:message-1",
            requested_tokens: 80,
        },
    );
    let (first, second) = tokio::join!(first, second);
    let accepted = usize::from(first.is_ok()) + usize::from(second.is_ok());
    assert_eq!(accepted, 1, "first={first:?} second={second:?}");
    let rejected = first.err().or_else(|| second.err()).unwrap();
    assert!(
        rejected.starts_with("TENANT_TOKEN_BUDGET_EXCEEDED"),
        "{rejected}"
    );
    let used: i64 = sqlx::query_scalar(
        "SELECT COALESCE(SUM(reserved_tokens), 0) FROM core_tenanttokenusage WHERE status = 'reserved'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(used, 80);
}

#[tokio::test]
async fn settlement_and_release_require_the_reserved_row() {
    let pool = pool().await;
    let first = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "agent-chat:thread-c",
            idempotency_key: "agent-chat:thread-c:message-1",
            requested_tokens: 20,
        },
    )
    .await
    .unwrap();
    settle(&pool, &first, 10).await.unwrap();
    let replay = settle(&pool, &first, 10).await.unwrap_err();
    assert!(
        replay.starts_with("TOKEN_RESERVATION_NOT_SETTLEABLE"),
        "{replay}"
    );

    let second = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "agent-chat:thread-d",
            idempotency_key: "agent-chat:thread-d:message-1",
            requested_tokens: 20,
        },
    )
    .await
    .unwrap();
    release(&pool, &second).await.unwrap();
    let replay = release(&pool, &second).await.unwrap_err();
    assert!(
        replay.starts_with("TOKEN_RESERVATION_NOT_RELEASABLE"),
        "{replay}"
    );
}

#[tokio::test]
async fn released_reservation_can_be_reused_without_unique_conflict() {
    let pool = pool().await;
    let first = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "agent-chat:thread-retry",
            idempotency_key: "agent-chat:thread-retry:message-1",
            requested_tokens: 40,
        },
    )
    .await
    .unwrap();
    release(&pool, &first).await.unwrap();
    let replay = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "agent-chat:thread-retry",
            idempotency_key: "agent-chat:thread-retry:message-1",
            requested_tokens: 40,
        },
    )
    .await
    .unwrap();
    assert_eq!(replay.id, first.id);
    settle(&pool, &replay, 30).await.unwrap();
    let status: String =
        sqlx::query_scalar("SELECT status FROM core_tenanttokenusage WHERE CAST(id AS TEXT) = ?")
            .bind(&first.id)
            .fetch_one(&pool)
            .await
            .unwrap();
    assert_eq!(status, "settled");
}

#[tokio::test]
async fn concurrent_first_use_creates_one_budget_row() {
    let pool = pool().await;
    sqlx::query("DELETE FROM core_tenanttokenbudget")
        .execute(&pool)
        .await
        .unwrap();
    let first = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "new-tenant",
            scope_ref: "agent-chat:thread-first-a",
            idempotency_key: "agent-chat:thread-first-a:message-1",
            requested_tokens: 10,
        },
    );
    let second = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "new-tenant",
            scope_ref: "agent-chat:thread-first-b",
            idempotency_key: "agent-chat:thread-first-b:message-1",
            requested_tokens: 10,
        },
    );
    let (first, second) = tokio::join!(first, second);
    assert!(first.is_ok(), "{first:?}");
    assert!(second.is_ok(), "{second:?}");
    let rows: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM core_tenanttokenbudget WHERE tenant_id = 'new-tenant'",
    )
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(rows, 1);
}

#[tokio::test]
async fn expired_reservation_cannot_be_settled() {
    let pool = pool().await;
    let reservation = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "agent-chat:thread-expired",
            idempotency_key: "agent-chat:thread-expired:message-1",
            requested_tokens: 25,
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE core_tenanttokenusage SET expires_at = datetime('now', '-1 minute') WHERE CAST(id AS TEXT) = ?")
        .bind(&reservation.id)
        .execute(&pool)
        .await
        .unwrap();
    let error = settle(&pool, &reservation, 20).await.unwrap_err();
    assert!(
        error.starts_with("TOKEN_RESERVATION_NOT_SETTLEABLE"),
        "{error}"
    );
}

#[tokio::test]
async fn expired_adhoc_reservation_is_reused_only_after_budget_is_rechecked() {
    let pool = pool().await;
    let first = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "agent-chat:thread-expiry",
            idempotency_key: "agent-chat:thread-expiry:message-1",
            requested_tokens: 100,
        },
    )
    .await
    .unwrap();
    sqlx::query("UPDATE core_tenanttokenusage SET expires_at = datetime('now', '-1 minute') WHERE CAST(id AS TEXT) = ?")
        .bind(&first.id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE core_tenanttokenbudget SET daily_limit = 50 WHERE tenant_id = 'tenant'")
        .execute(&pool)
        .await
        .unwrap();
    let error = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "agent-chat:thread-expiry",
            idempotency_key: "agent-chat:thread-expiry:message-1",
            requested_tokens: 100,
        },
    )
    .await
    .unwrap_err();
    assert!(error.starts_with("TENANT_TOKEN_BUDGET_EXCEEDED"), "{error}");

    sqlx::query("UPDATE core_tenanttokenbudget SET daily_limit = 150 WHERE tenant_id = 'tenant'")
        .execute(&pool)
        .await
        .unwrap();
    let replay = reserve_adhoc(
        &pool,
        false,
        AdHocRequest {
            tenant_id: "tenant",
            scope_ref: "agent-chat:thread-expiry",
            idempotency_key: "agent-chat:thread-expiry:message-1",
            requested_tokens: 100,
        },
    )
    .await
    .unwrap();
    assert_eq!(replay.id, first.id);
    let valid: i64 = sqlx::query_scalar(
        "SELECT CASE WHEN expires_at > datetime('now') THEN 1 ELSE 0 END FROM core_tenanttokenusage WHERE CAST(id AS TEXT) = ?",
    )
    .bind(&first.id)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(valid, 1);
    settle(&pool, &replay, 80).await.unwrap();
}

#[tokio::test]
async fn expired_agent_run_reservation_is_reused_only_after_budget_is_rechecked() {
    let pool = pool().await;
    sqlx::query("UPDATE core_tenanttokenbudget SET daily_limit = 200 WHERE tenant_id = 'tenant'")
        .execute(&pool)
        .await
        .unwrap();
    let request = || ReservationRequest {
        tenant_id: "tenant",
        task_id: "task-1",
        agent_run_id: Some("run-1"),
        workflow_run_id: None,
        run_id: "run-1",
        step: "provider-call",
        lease_token: "lease-1",
        requested_tokens: 100,
    };
    let first = reserve(&pool, false, request()).await.unwrap();
    sqlx::query("UPDATE core_tenanttokenusage SET expires_at = datetime('now', '-1 minute') WHERE CAST(id AS TEXT) = ?")
        .bind(&first.id)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE core_tenanttokenbudget SET daily_limit = 50 WHERE tenant_id = 'tenant'")
        .execute(&pool)
        .await
        .unwrap();
    let error = reserve(&pool, false, request()).await.unwrap_err();
    assert!(error.starts_with("TENANT_TOKEN_BUDGET_EXCEEDED"), "{error}");
    sqlx::query("UPDATE core_tenanttokenbudget SET daily_limit = 200 WHERE tenant_id = 'tenant'")
        .execute(&pool)
        .await
        .unwrap();
    let replay = reserve(&pool, false, request()).await.unwrap();
    assert_eq!(replay.id, first.id);
    settle(&pool, &replay, 90).await.unwrap();
}
