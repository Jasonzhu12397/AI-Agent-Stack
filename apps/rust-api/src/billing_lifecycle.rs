#![allow(clippy::result_large_err)]

use axum::extract::{Path, Query, State};
use axum::http::HeaderMap;
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde::Deserialize;
use serde_json::{json, Value};
use sqlx::{AnyPool, Row};

use crate::billing_api::{
    append_billing_audit_public as append_billing_audit, require_user, tenant_admin, tenant_member,
};
use crate::proxy::AppState;
use crate::tenancy::normalize_timestamp;

/// Tax configuration attached to every invoice for a tenant.
///
/// Rates are stored in basis points (1/100 of a percent) so that fractional
/// sales tax rates survive a round trip without floating point drift.
#[derive(Debug, Deserialize)]
pub struct TaxSummaryQuery {
    pub from: Option<String>,
    pub to: Option<String>,
}

pub(crate) struct TaxProfile {
    pub legal_name: String,
    pub tax_id: String,
    pub country: String,
    pub rate_bps: i64,
    pub label: String,
}

impl TaxProfile {
    fn empty() -> TaxProfile {
        TaxProfile {
            legal_name: String::new(),
            tax_id: String::new(),
            country: String::new(),
            rate_bps: 0,
            label: String::new(),
        }
    }

    pub(crate) fn payload(&self) -> Value {
        json!({
            "legal_name": self.legal_name,
            "tax_id": self.tax_id,
            "country": self.country,
            "tax_rate_bps": self.rate_bps,
            "tax_label": self.label,
        })
    }
}

pub(crate) async fn tax_profile(pool: &AnyPool, tenant_id: &str) -> Result<TaxProfile, String> {
    let row = sqlx::query(
        "SELECT legal_name, tax_id, country, tax_rate_bps, tax_label \
         FROM core_billingprofile WHERE CAST(tenant_id AS TEXT) = ? LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    let Some(row) = row else {
        return Ok(TaxProfile::empty());
    };
    Ok(TaxProfile {
        legal_name: row.try_get("legal_name").unwrap_or_default(),
        tax_id: row.try_get("tax_id").unwrap_or_default(),
        country: row.try_get("country").unwrap_or_default(),
        rate_bps: row.try_get("tax_rate_bps").unwrap_or(0),
        label: row.try_get("tax_label").unwrap_or_default(),
    })
}

/// Split a net price into net and tax using half-up rounding.
pub(crate) fn tax_breakdown(subtotal_cents: i64, rate_bps: i64) -> (i64, i64) {
    if subtotal_cents <= 0 || rate_bps <= 0 {
        return (subtotal_cents.max(0), 0);
    }
    let tax = (subtotal_cents.saturating_mul(rate_bps) + 5_000) / 10_000;
    (subtotal_cents, tax)
}

pub async fn get_tax_profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return crate::billing_api::unavailable_response();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return crate::billing_api::not_found_response();
    }
    let profile = match tax_profile(pool, &tenant_id).await {
        Ok(profile) => profile,
        Err(error) => return crate::billing_api::database_error_response(error),
    };
    Json(json!({"tax_profile": profile.payload()})).into_response()
}

pub async fn put_tax_profile(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return crate::billing_api::unavailable_response();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return crate::billing_api::not_found_response();
    }
    match tenant_admin(pool, &tenant_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return crate::billing_api::admin_required_response(),
        Err(error) => return crate::billing_api::database_error_response(error),
    }
    let legal_name = payload
        .get("legal_name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let tax_id = payload
        .get("tax_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let country = payload
        .get("country")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_ascii_uppercase();
    let label = payload
        .get("tax_label")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let rate_bps = payload
        .get("tax_rate_bps")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if legal_name.len() > 160 || tax_id.len() > 64 {
        return bad_request(
            "TAX_PROFILE_INVALID",
            "legal_name is limited to 160 characters and tax_id to 64.",
        );
    }
    if country.len() != 2 {
        return bad_request(
            "TAX_PROFILE_INVALID",
            "country must be an ISO 3166-1 alpha-2 code.",
        );
    }
    if !(0..=3000).contains(&rate_bps) {
        return bad_request(
            "TAX_PROFILE_INVALID",
            "tax_rate_bps must be between 0 and 3000 (0% to 30%).",
        );
    }
    if label.len() > 64 {
        return bad_request(
            "TAX_PROFILE_INVALID",
            "tax_label is limited to 64 characters.",
        );
    }
    let now = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let existing = match sqlx::query(
        "SELECT CAST(id AS TEXT) AS id FROM core_billingprofile WHERE CAST(tenant_id AS TEXT) = ? LIMIT 1",
    )
    .bind(&tenant_id)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(error) => return crate::billing_api::database_error_response(error.to_string()),
    };
    let result = match existing {
        Some(row) => {
            let id: String = row.try_get("id").unwrap_or_default();
            sqlx::query(
                "UPDATE core_billingprofile SET legal_name = ?, tax_id = ?, country = ?, \
                 tax_rate_bps = ?, tax_label = ?, updated_at = ? WHERE CAST(id AS TEXT) = ?",
            )
            .bind(&legal_name)
            .bind(&tax_id)
            .bind(&country)
            .bind(rate_bps)
            .bind(&label)
            .bind(&now)
            .bind(&id)
            .execute(pool)
            .await
            .map(|_| id)
        }
        None => {
            let id = uuid::Uuid::new_v4().to_string();
            sqlx::query(
                "INSERT INTO core_billingprofile (id, tenant_id, legal_name, tax_id, country, \
                 tax_rate_bps, tax_label, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(&id)
            .bind(&tenant_id)
            .bind(&legal_name)
            .bind(&tax_id)
            .bind(&country)
            .bind(rate_bps)
            .bind(&label)
            .bind(&now)
            .bind(&now)
            .execute(pool)
            .await
            .map(|_| id)
        }
    };
    if let Err(error) = result {
        return crate::billing_api::database_error_response(error.to_string());
    }
    if let Err(response) = append_billing_audit(
        &state,
        &tenant_id,
        "billing.tax_profile.updated",
        "billing_profile",
        &tax_id,
        user.id,
        json!({"country": country, "tax_rate_bps": rate_bps}),
    )
    .await
    {
        return response;
    }
    Json(json!({
        "tax_profile": {
            "legal_name": legal_name,
            "tax_id": tax_id,
            "country": country,
            "tax_rate_bps": rate_bps,
            "tax_label": label,
        }
    }))
    .into_response()
}

fn valid_day(value: &str) -> bool {
    chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok()
}

pub async fn get_tax_summary(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Query(query): Query<TaxSummaryQuery>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return crate::billing_api::unavailable_response();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return crate::billing_api::not_found_response();
    }
    match tenant_admin(pool, &tenant_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return crate::billing_api::admin_required_response(),
        Err(error) => return crate::billing_api::database_error_response(error),
    }
    let from = query.from.unwrap_or_default().trim().to_string();
    let to = query.to.unwrap_or_default().trim().to_string();
    if (!from.is_empty() && !valid_day(&from)) || (!to.is_empty() && !valid_day(&to)) {
        return bad_request(
            "TAX_SUMMARY_INVALID_RANGE",
            "from and to must be YYYY-MM-DD dates.",
        );
    }
    if !from.is_empty() && !to.is_empty() && from > to {
        return bad_request("TAX_SUMMARY_INVALID_RANGE", "from must not be after to.");
    }
    let mut sql = String::from(
        "SELECT currency, COUNT(*) AS orders, \
         COALESCE(SUM(subtotal_cents), 0) AS subtotal_cents, \
         COALESCE(SUM(tax_cents), 0) AS tax_cents, \
         COALESCE(SUM(amount_cents), 0) AS total_cents, \
         COALESCE(SUM(refunded_cents), 0) AS refunded_cents, \
         COALESCE(SUM(subtotal_cents - refunded_subtotal_cents), 0) AS net_subtotal_cents, \
         COALESCE(SUM(tax_cents - refunded_tax_cents), 0) AS net_tax_cents, \
         COALESCE(SUM(amount_cents - refunded_cents), 0) AS net_total_cents \
         FROM core_order WHERE CAST(tenant_id AS TEXT) = ? \
         AND status IN ('paid', 'partial_refunded', 'refunded')",
    );
    if !from.is_empty() {
        sql.push_str(" AND created_at >= ?");
    }
    if !to.is_empty() {
        sql.push_str(" AND created_at < date(?, '+1 day')");
    }
    sql.push_str(" GROUP BY currency ORDER BY currency");
    let mut statement = sqlx::query(sqlx::AssertSqlSafe(sql)).bind(&tenant_id);
    if !from.is_empty() {
        statement = statement.bind(&from);
    }
    if !to.is_empty() {
        statement = statement.bind(&to);
    }
    let rows = match statement.fetch_all(pool).await {
        Ok(rows) => rows,
        Err(error) => return crate::billing_api::database_error_response(error.to_string()),
    };
    let mut totals = Vec::new();
    for row in rows {
        totals.push(json!({
            "currency": row.try_get::<String, _>("currency").unwrap_or_default(),
            "orders": row.try_get::<i64, _>("orders").unwrap_or(0),
            "subtotal_cents": row.try_get::<i64, _>("subtotal_cents").unwrap_or(0),
            "tax_cents": row.try_get::<i64, _>("tax_cents").unwrap_or(0),
            "total_cents": row.try_get::<i64, _>("total_cents").unwrap_or(0),
            "refunded_cents": row.try_get::<i64, _>("refunded_cents").unwrap_or(0),
            "net_subtotal_cents": row.try_get::<i64, _>("net_subtotal_cents").unwrap_or(0),
            "net_tax_cents": row.try_get::<i64, _>("net_tax_cents").unwrap_or(0),
            "net_total_cents": row.try_get::<i64, _>("net_total_cents").unwrap_or(0),
        }));
    }
    Json(json!({
        "from": if from.is_empty() { Value::Null } else { json!(from) },
        "to": if to.is_empty() { Value::Null } else { json!(to) },
        "totals": totals,
    }))
    .into_response()
}

pub async fn get_dunning(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return crate::billing_api::unavailable_response();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return crate::billing_api::not_found_response();
    }
    let created = if crate::tenancy::is_postgres(&state) {
        "to_char(attempt.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')"
    } else {
        "strftime('%Y-%m-%dT%H:%M:%fZ', attempt.created_at)"
    };
    let sql = format!(
        "SELECT CAST(attempt.id AS TEXT) AS id, attempt.attempt_no, attempt.status, \
         attempt.reason, CAST(attempt.order_id AS TEXT) AS order_id, \
         CAST(attempt.subscription_id AS TEXT) AS subscription_id, {created} AS created_at \
         FROM core_dunningattempt attempt \
         WHERE CAST(attempt.tenant_id AS TEXT) = ? ORDER BY attempt.created_at DESC LIMIT 50"
    );
    let rows = match sqlx::query(sqlx::AssertSqlSafe(sql))
        .bind(&tenant_id)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => return crate::billing_api::database_error_response(error.to_string()),
    };
    let attempts: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "id": row.try_get::<String, _>("id").unwrap_or_default(),
                "attempt_no": row.try_get::<i64, _>("attempt_no").unwrap_or(1),
                "status": row.try_get::<String, _>("status").unwrap_or_default(),
                "reason": row.try_get::<String, _>("reason").unwrap_or_default(),
                "order_id": row.try_get::<Option<String>, _>("order_id").ok().flatten(),
                "subscription_id": row.try_get::<String, _>("subscription_id").unwrap_or_default(),
                "created_at": row.try_get::<String, _>("created_at").ok().map(|value| normalize_timestamp(&value)),
            })
        })
        .collect();
    Json(json!({"count": attempts.len(), "attempts": attempts})).into_response()
}

pub async fn put_auto_renew(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return crate::billing_api::unavailable_response();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return crate::billing_api::not_found_response();
    }
    match tenant_admin(pool, &tenant_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return crate::billing_api::admin_required_response(),
        Err(error) => return crate::billing_api::database_error_response(error),
    }
    let Some(enabled) = payload.get("enabled").and_then(Value::as_bool) else {
        return bad_request(
            "SUBSCRIPTION_AUTO_RENEW_INVALID",
            "enabled must be a boolean.",
        );
    };
    let mode = if enabled { "auto" } else { "manual" };
    let now = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let existing = sqlx::query(
        "SELECT CAST(id AS TEXT) AS id FROM core_subscription WHERE CAST(tenant_id AS TEXT) = ? \
         AND status IN ('trialing', 'active', 'past_due') ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&tenant_id)
    .fetch_optional(pool)
    .await;
    let row = match existing {
        Ok(Some(row)) => row,
        Ok(None) => {
            return bad_request(
                "SUBSCRIPTION_NOT_FOUND",
                "No live subscription exists for this tenant.",
            )
        }
        Err(error) => return crate::billing_api::database_error_response(error.to_string()),
    };
    let subscription_id: String = row.try_get("id").unwrap_or_default();
    if let Err(error) = sqlx::query(
        "UPDATE core_subscription SET renewal_mode = ?, updated_at = ? WHERE CAST(id AS TEXT) = ?",
    )
    .bind(mode)
    .bind(&now)
    .bind(&subscription_id)
    .execute(pool)
    .await
    {
        return crate::billing_api::database_error_response(error.to_string());
    }
    if let Err(response) = append_billing_audit(
        &state,
        &tenant_id,
        "billing.subscription.renewal_mode_changed",
        "subscription",
        &subscription_id,
        user.id,
        json!({"renewal_mode": mode}),
    )
    .await
    {
        return response;
    }
    Json(json!({"subscription_id": subscription_id, "renewal_mode": mode})).into_response()
}

fn bad_request(code: &str, message: &str) -> Response {
    (
        axum::http::StatusCode::BAD_REQUEST,
        Json(json!({"error": {"code": code, "message": message, "details": {}}})),
    )
        .into_response()
}
