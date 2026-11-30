//! Expire abandoned pending orders.
//!
//! A customer can close an unpaid order from the payment dialog, but an
//! abandoned browser tab leaves the row pending forever. The sweeper queries
//! the provider first: a paid order is never closed locally, and a provider
//! error leaves the order untouched for the normal settlement poll to resolve.

use std::time::Duration;

use serde_json::json;
use sqlx::Row;

use crate::proxy::AppState;

const DEFAULT_INTERVAL_SECONDS: u64 = 900;
const DEFAULT_TTL_SECONDS: i64 = 3600;

fn env_number(name: &str, fallback: i64) -> i64 {
    std::env::var(name)
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .filter(|value| *value >= 0)
        .unwrap_or(fallback)
}

pub fn spawn(state: AppState) {
    let interval = env_number(
        "BILLING_ORDER_SWEEP_SECONDS",
        DEFAULT_INTERVAL_SECONDS as i64,
    );
    if interval == 0 {
        return;
    }
    tokio::spawn(async move {
        let mut ticker = tokio::time::interval(Duration::from_secs(interval as u64));
        // Skip the immediate first tick so a restart does not sweep twice.
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let ttl = env_number("BILLING_ORDER_TTL_SECONDS", DEFAULT_TTL_SECONDS);
            if ttl == 0 {
                continue;
            }
            match sweep(&state, ttl).await {
                Ok(0) => {}
                Ok(count) => tracing::info!(count, "expired abandoned pending orders"),
                Err(error) => tracing::warn!(%error, "order expiry sweep failed"),
            }
        }
    });
}

pub async fn sweep(state: &AppState, ttl_seconds: i64) -> Result<usize, String> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Ok(0);
    };
    let postgres = crate::tenancy::is_postgres(state);
    let cutoff = if postgres {
        format!("NOW() - INTERVAL '{ttl_seconds} seconds'")
    } else {
        format!("datetime('now', '-{ttl_seconds} seconds')")
    };
    let rows = sqlx::query(sqlx::AssertSqlSafe(
        (format!(
            "SELECT CAST(id AS TEXT) AS id, CAST(tenant_id AS TEXT) AS tenant_id, channel, \
         amount_cents, currency, provider_trade_no, CAST(created_at AS TEXT) AS created \
         FROM core_order WHERE status IN ('created', 'pending') AND created_at < {cutoff} \
         ORDER BY created_at LIMIT 200"
        ))
        .to_string(),
    ))
    .fetch_all(pool)
    .await
    .map_err(|error| error.to_string())?;
    let mut expired = 0_usize;
    for row in rows {
        let order_id: String = row.try_get("id").unwrap_or_default();
        let tenant_id: String = row.try_get("tenant_id").unwrap_or_default();
        let channel: String = row.try_get("channel").unwrap_or_default();
        let amount_cents: i64 = row.try_get("amount_cents").unwrap_or(0);
        let currency: String = row
            .try_get("currency")
            .unwrap_or_else(|_| "CNY".to_string());
        let trade_no: String = row.try_get("provider_trade_no").unwrap_or_default();
        let fake = trade_no.starts_with("fake-");
        let context = crate::payments::OrderContext {
            id: order_id.clone(),
            amount_cents,
            currency,
            plan_code: String::new(),
        };
        if crate::payments::is_configured(state, &channel).await {
            match crate::payments::query_order(state, &channel, &context).await {
                Ok(provider) if provider.status == "paid" => {
                    if provider
                        .amount_cents
                        .is_some_and(|value| value != amount_cents)
                    {
                        tracing::warn!(order_id, "provider amount does not match the order");
                        continue;
                    }
                    if let Err(error) = crate::billing_api::record_paid_order(
                        state, &tenant_id, &order_id, &channel,
                    )
                    .await
                    {
                        tracing::warn!(%error, "could not settle a provider-paid order");
                    }
                    continue;
                }
                Ok(_) | Err(_) if fake => {}
                Ok(_) => {}
                Err(_) => continue,
            }
            if crate::payments::close_payment(state, &channel, &context)
                .await
                .is_err()
            {
                let _ = crate::audit::record_event(
                    pool,
                    state.config.database_url.as_deref().unwrap_or(""),
                    crate::audit::AuditEvent {
                        tenant_id: Some(&tenant_id),
                        project_id: None,
                        event_type: "billing.order.expire_failed",
                        resource_type: "order",
                        resource_id: &order_id,
                        outcome: "failure",
                        actor_id: None,
                        request_id: "",
                        remote_addr: None,
                        user_agent: "order-expiry",
                        metadata: json!({"channel": channel}),
                    },
                )
                .await;
                continue;
            }
        } else if !fake {
            continue;
        }
        let now = if postgres { "NOW()" } else { "datetime('now')" };
        let result = sqlx::query(sqlx::AssertSqlSafe(
            (format!(
                "UPDATE core_order SET status = 'closed', updated_at = {now} \
             WHERE CAST(id AS TEXT) = ? AND status IN ('created', 'pending')"
            ))
            .to_string(),
        ))
        .bind(&order_id)
        .execute(pool)
        .await
        .map_err(|error| error.to_string())?;
        if result.rows_affected() == 0 {
            continue;
        }
        expired += 1;
        let _ = crate::audit::record_event(
            pool,
            state.config.database_url.as_deref().unwrap_or(""),
            crate::audit::AuditEvent {
                tenant_id: Some(&tenant_id),
                project_id: None,
                event_type: "billing.order.expired",
                resource_type: "order",
                resource_id: &order_id,
                outcome: "success",
                actor_id: None,
                request_id: "",
                remote_addr: None,
                user_agent: "order-expiry",
                metadata: json!({"channel": channel, "ttl_seconds": ttl_seconds}),
            },
        )
        .await;
    }
    Ok(expired)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_number_ignores_invalid_values() {
        assert_eq!(env_number("BILLING_ORDER_SWEEP_TEST_MISSING", 900), 900);
        assert!(env_number("PATH", 30) == 30 || env_number("PATH", 30) > 0);
    }
}
