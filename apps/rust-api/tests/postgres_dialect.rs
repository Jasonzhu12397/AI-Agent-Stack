use sqlx::{AnyPool, Row};

/// Confirms that shared Rust SQL written in the SQLite dialect executes on the
/// PostgreSQL backend the platform ships in production.
#[tokio::test]
async fn sqlite_dialect_sql_runs_on_postgres() {
    let Ok(url) = std::env::var("DATABASE_URL") else {
        return;
    };
    if !url.starts_with("postgres") {
        return;
    }
    sqlx::any::install_default_drivers();
    let pool = AnyPool::connect(&url).await.unwrap();
    let row = sqlx::query(
        "SELECT CAST(? AS TEXT) AS value, strftime('%Y-%m-%d', CURRENT_TIMESTAMP) AS day, \
         json_extract('{\"kind\":\"task\"}', '$.kind') AS kind WHERE ? = ?",
    )
    .bind("bound")
    .bind(1_i64)
    .bind(1_i64)
    .fetch_one(&pool)
    .await
    .unwrap();
    assert_eq!(row.try_get::<String, _>("value").unwrap(), "bound");
    assert_eq!(row.try_get::<String, _>("day").unwrap().len(), 10);
    assert_eq!(row.try_get::<String, _>("kind").unwrap(), "task");
    pool.close().await;
}
