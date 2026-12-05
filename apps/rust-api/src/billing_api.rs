#![allow(clippy::result_large_err)]

use aes_gcm::aead::{Aead, KeyInit, Payload};
use aes_gcm::{Aes256Gcm, Nonce};
use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine;
use chrono::{Datelike, TimeZone};
use serde_json::{json, Value};
use sha2::Digest;
use sqlx::{AnyPool, Row};

use crate::context::{authenticate, AuthError};
use crate::proxy::AppState;
use crate::tenancy::{is_postgres, normalize_timestamp};

pub async fn list_plans(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    let providers = payment_providers(&state).await;
    let true_literal = if is_postgres(&state) { "TRUE" } else { "1" };
    let features = json_text(&state, "plan.features");
    let sql = format!(
        "SELECT CAST(plan.id AS TEXT) AS id, plan.code, plan.name, plan.description, \
         plan.interval, plan.price_cents, plan.currency, plan.token_quota_daily, \
         plan.token_quota_monthly, {features} AS features_text, plan.region_scope, \
         CAST(plan.active AS INTEGER) AS active_int FROM core_plan plan \
         WHERE plan.active = {true_literal} ORDER BY plan.price_cents, plan.code"
    );
    let rows = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => return database_error(error.to_string()),
    };
    let results: Vec<Value> = rows
        .iter()
        .map(|row| {
            let available = !providers.is_empty();
            json!({
                "id": row.try_get::<String, _>("id").unwrap_or_default(),
                "code": row.try_get::<String, _>("code").unwrap_or_default(),
                "name": row.try_get::<String, _>("name").unwrap_or_default(),
                "description": row.try_get::<String, _>("description").unwrap_or_default(),
                "interval": row.try_get::<String, _>("interval").unwrap_or_default(),
                "price_cents": row.try_get::<i64, _>("price_cents").unwrap_or_default(),
                "currency": row.try_get::<String, _>("currency").unwrap_or_default(),
                "token_quota_daily": row.try_get::<i64, _>("token_quota_daily").unwrap_or_default(),
                "token_quota_monthly": row.try_get::<i64, _>("token_quota_monthly").unwrap_or_default(),
                "features": parse_json(row.try_get::<Option<String>, _>("features_text").ok().flatten()).unwrap_or_else(|| json!([])),
                "region_scope": row.try_get::<String, _>("region_scope").unwrap_or_default(),
                "active": row.try_get::<i64, _>("active_int").unwrap_or(0) != 0,
                "purchasable": available,
                "reason_code": if available { Value::Null } else { Value::String("PAYMENT_PROVIDER_NOT_CONFIGURED".into()) },
            })
        })
        .collect();
    Json(json!({"results": results})).into_response()
}

pub async fn get_subscription(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    let started = timestamp(&state, "subscription", "started_at");
    let period_start = timestamp(&state, "subscription", "current_period_start");
    let period_end = timestamp(&state, "subscription", "current_period_end");
    let sql = format!(
        "SELECT CAST(subscription.id AS TEXT) AS id, plan.code AS plan_code, subscription.status, \
         {started} AS started, {period_start} AS period_start, {period_end} AS period_end, \
         CAST(subscription.cancel_at_period_end AS INTEGER) AS cancel_int, \
         subscription.renewal_mode FROM core_subscription subscription \
         JOIN core_plan plan ON CAST(plan.id AS TEXT) = CAST(subscription.plan_id AS TEXT) \
         WHERE CAST(subscription.tenant_id AS TEXT) = ? \
         ORDER BY subscription.created_at DESC LIMIT 1"
    );
    let row = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&tenant_id)
        .fetch_optional(pool)
        .await
    {
        Ok(row) => row,
        Err(error) => return database_error(error.to_string()),
    };
    let subscription = match row {
        None => Value::Null,
        Some(row) => {
            let started_at: Option<String> = row.try_get("started").ok();
            let period_start_at: Option<String> = row.try_get("period_start").ok();
            let period_end_at: Option<String> = row.try_get("period_end").ok();
            let cancel = row.try_get::<i64, _>("cancel_int").unwrap_or(0) != 0;
            json!({
                "id": row.try_get::<String, _>("id").unwrap_or_default(),
                "plan": row.try_get::<String, _>("plan_code").unwrap_or_default(),
                "status": row.try_get::<String, _>("status").unwrap_or_default(),
                "started_at": started_at.as_deref().map(normalize_timestamp),
                "current_period_start": period_start_at.as_deref().map(normalize_timestamp),
                "current_period_end": period_end_at.as_deref().map(normalize_timestamp),
                "cancel_at_period_end": cancel,
                "renewal_mode": row.try_get::<String, _>("renewal_mode").unwrap_or_default(),
                "cancel_effective_at": if cancel { period_end_at.as_deref().map(normalize_timestamp) } else { None },
            })
        }
    };
    Json(json!({"subscription": subscription, "source": "authoritative"})).into_response()
}

pub async fn get_usage(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    let budget = match ensure_budget(&state, &tenant_id).await {
        Ok(budget) => budget,
        Err(response) => return response,
    };
    let now = chrono::Utc::now();
    let day_start = now.date_naive().and_hms_opt(0, 0, 0).unwrap().and_utc();
    let today = now.date_naive();
    let month_start = chrono::NaiveDate::from_ymd_opt(today.year(), today.month(), 1)
        .unwrap()
        .and_hms_opt(0, 0, 0)
        .unwrap()
        .and_utc();
    let day_end = day_start + chrono::Duration::days(1);
    let month_end = if month_start.month() == 12 {
        chrono::NaiveDate::from_ymd_opt(month_start.year() + 1, 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
    } else {
        chrono::NaiveDate::from_ymd_opt(month_start.year(), month_start.month() + 1, 1)
            .unwrap()
            .and_hms_opt(0, 0, 0)
            .unwrap()
            .and_utc()
    };
    let daily_used = match period_usage(&state, &tenant_id, day_start, now).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let monthly_used = match period_usage(&state, &tenant_id, month_start, now).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let history = match usage_history(&state, &tenant_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let grants = match grant_history(&state, &tenant_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let daily_limit = budget.0;
    let monthly_limit = budget.1;
    Json(json!({
        "daily_limit": daily_limit,
        "monthly_limit": monthly_limit,
        "daily_used": daily_used,
        "monthly_used": monthly_used,
        "remaining_daily": (daily_limit - daily_used).max(0),
        "remaining_monthly": (monthly_limit - monthly_used).max(0),
        "reset_at": rfc3339(day_end),
        "monthly_reset_at": rfc3339(month_end),
        "period_start": rfc3339(day_start),
        "period_end": rfc3339(day_end),
        "limits_source": "tenant_budget",
        "history": history,
        "grants": grants,
    }))
    .into_response()
}

/// Readiness per payment channel, reporting slot names only: configuration
/// metadata, never a reference URI or a secret value.
pub async fn payment_channel_diagnostics(state: &AppState) -> Vec<Value> {
    let mut diagnostics = Vec::new();
    for (channel, env_names, slots) in [
        (
            "alipay",
            vec![
                "ALIPAY_APP_ID",
                "ALIPAY_PRIVATE_KEY",
                "ALIPAY_PUBLIC_KEY",
                "ALIPAY_NOTIFY_URL",
            ],
            vec!["app_id", "private_key", "public_key", "notify_url"],
        ),
        (
            "wechat",
            vec![
                "WECHATPAY_APPID",
                "WECHATPAY_MCHID",
                "WECHATPAY_API_V3_KEY",
                "WECHATPAY_CERT_SERIAL_NO",
                "WECHATPAY_PRIVATE_KEY",
                "WECHATPAY_PLATFORM_CERT",
                "WECHATPAY_NOTIFY_URL",
            ],
            vec![
                "appid",
                "mchid",
                "api_v3_key",
                "serial_no",
                "private_key",
                "platform_cert",
                "notify_url",
            ],
        ),
    ] {
        let missing = missing_slots(state, channel, &env_names, &slots).await;
        diagnostics.push(json!({
            "channel": channel,
            "configured": missing.is_empty(),
            "missing": missing,
            "required": slots,
        }));
    }
    diagnostics
}

/// Environment prefixes a payment channel may read.
pub fn payment_env_prefixes() -> Vec<String> {
    vec!["WECHATPAY_".to_string(), "ALIPAY_".to_string()]
}

pub async fn get_capabilities(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    let diagnostics = payment_channel_diagnostics(&state).await;
    let mut channels: Vec<String> = diagnostics
        .iter()
        .filter(|entry| entry.get("configured").and_then(Value::as_bool) == Some(true))
        .filter_map(|entry| {
            entry
                .get("channel")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    channels.sort();
    let available = !channels.is_empty();
    Json(json!({
        "payment": {
            "available": available,
            "channels": channels,
            "reason_code": if available { Value::Null } else { Value::String("PAYMENT_PROVIDER_NOT_CONFIGURED".into()) },
            "diagnostics": diagnostics,
        }
    }))
    .into_response()
}

pub async fn list_orders(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    let sql = order_select(&state, "ORDER BY order_row.created_at DESC");
    let rows = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&tenant_id)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => return database_error(error.to_string()),
    };
    let results: Vec<Value> = rows.iter().map(order_payload).collect();
    Json(json!({"results": results})).into_response()
}

pub async fn get_order(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, order_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    let sql = order_select(&state, "AND CAST(order_row.id AS TEXT) = ? LIMIT 1");
    let row = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&tenant_id)
        .bind(&order_id)
        .fetch_optional(pool)
        .await
    {
        Ok(row) => row,
        Err(error) => return database_error(error.to_string()),
    };
    let Some(row) = row else {
        return not_found();
    };
    let payment_text: Option<String> = row.try_get("payment_text").ok();
    let payment = payment_text.and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let mut payload = order_payload(&row);
    if let Some(payment) = payment.filter(|value| !value.is_null()) {
        payload["payment"] = payment;
    }
    Json(payload).into_response()
}

pub async fn get_invoice(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, order_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    let sql = order_select(&state, "AND CAST(order_row.id AS TEXT) = ? LIMIT 1");
    let row = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&tenant_id)
        .bind(&order_id)
        .fetch_optional(pool)
        .await
    {
        Ok(row) => row,
        Err(error) => return database_error(error.to_string()),
    };
    let Some(row) = row else {
        return not_found();
    };
    let payload = order_payload(&row);
    if payload["status"].as_str() != Some("paid") {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": {"code": "INVOICE_ORDER_NOT_PAID", "message": "Only paid orders have an invoice.", "details": {}}})),
        )
            .into_response();
    }
    Json(json!({
        "invoice_number": format!("INV-{}", order_id),
        "issued_at": payload["paid_at"],
        "seller": seller_identity(),
        "buyer": payload["invoice"],
        "lines": [{
            "description": payload["plan"],
            "quantity": 1,
            "subtotal_cents": payload["subtotal_cents"],
            "tax_cents": payload["tax_cents"],
            "total_cents": payload["amount_cents"],
        }],
        "totals": {
            "subtotal_cents": payload["subtotal_cents"],
            "tax_cents": payload["tax_cents"],
            "total_cents": payload["amount_cents"],
            "refunded_cents": payload["refunded_cents"],
            "net_cents": payload["amount_cents"].as_i64().unwrap_or(0)
                - payload["refunded_cents"].as_i64().unwrap_or(0),
        },
        "order": {
            "id": payload["id"],
            "plan": payload["plan"],
            "currency": payload["currency"],
            "subtotal_cents": payload["subtotal_cents"],
            "tax_cents": payload["tax_cents"],
            "tax_rate_bps": payload["tax_rate_bps"],
            "tax_label": payload["tax_label"],
            "amount_cents": payload["amount_cents"],
            "refunded_cents": payload["refunded_cents"],
            "channel": payload["channel"],
        },
    }))
    .into_response()
}

/// Platform seller identity for issued invoices.
///
/// The seller is the platform operator, not the tenant, so it is deployment
/// configuration rather than tenant billing data. An unset legal name is
/// reported as empty instead of guessing one.
fn seller_identity() -> Value {
    seller_identity_from(|key| std::env::var(key).ok())
}

fn seller_identity_from<F>(lookup: F) -> Value
where
    F: Fn(&str) -> Option<String>,
{
    let legal_name = lookup("BILLING_SELLER_LEGAL_NAME")
        .unwrap_or_default()
        .trim()
        .to_string();
    let tax_id = lookup("BILLING_SELLER_TAX_ID")
        .unwrap_or_default()
        .trim()
        .to_string();
    let country = lookup("BILLING_SELLER_COUNTRY")
        .unwrap_or_default()
        .trim()
        .to_uppercase();
    json!({
        "legal_name": legal_name,
        "tax_id": tax_id,
        "country": country,
    })
}

pub async fn get_invoice_html(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, order_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    let sql = order_select(&state, "AND CAST(order_row.id AS TEXT) = ? LIMIT 1");
    let row = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&tenant_id)
        .bind(&order_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error.to_string()),
    };
    let payload = order_payload(&row);
    if payload["status"].as_str() != Some("paid") {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": {"code": "INVOICE_ORDER_NOT_PAID", "message": "Only paid orders have an invoice.", "details": {}}})),
        )
            .into_response();
    }
    let document = render_invoice_html(&order_id, &payload, &seller_identity());
    (
        StatusCode::OK,
        [(
            "content-type".to_string(),
            "text/html; charset=utf-8".to_string(),
        )],
        document,
    )
        .into_response()
}

pub async fn get_invoice_pdf(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, order_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    let sql = order_select(&state, "AND CAST(order_row.id AS TEXT) = ? LIMIT 1");
    let row = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&tenant_id)
        .bind(&order_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error.to_string()),
    };
    let payload = order_payload(&row);
    if payload["status"].as_str() != Some("paid") {
        return (
            StatusCode::CONFLICT,
            Json(json!({"error": {"code": "INVOICE_ORDER_NOT_PAID", "message": "Only paid orders have an invoice.", "details": {}}})),
        )
            .into_response();
    }
    match render_invoice_pdf(&order_id, &payload, &seller_identity()) {
        Ok(bytes) => (
            StatusCode::OK,
            [
                ("content-type".to_string(), "application/pdf".to_string()),
                (
                    "content-disposition".to_string(),
                    format!("inline; filename=\"INV-{order_id}.pdf\""),
                ),
            ],
            bytes,
        )
            .into_response(),
        Err(message) => database_error(message),
    }
}

/// Encode text as a PDF Identity-H UTF-16BE hex string.
fn pdf_text(text: &str) -> String {
    let mut encoded = String::new();
    for unit in text.encode_utf16() {
        encoded.push_str(&format!("{unit:04X}"));
    }
    encoded
}

/// Minimal single-page invoice PDF using the standard CJK font STSong-Light.
///
/// The document is generated from the frozen order snapshot. It deliberately
/// contains no external resources, so it remains self-contained and printable.
fn render_invoice_pdf(order_id: &str, order: &Value, seller: &Value) -> Result<Vec<u8>, String> {
    let number = format!("INV-{order_id}");
    let currency = order["currency"].as_str().unwrap_or("");
    let buyer = &order["invoice"];
    let lines = vec![
        ("Invoice".to_string(), 18),
        (number.clone(), 13),
        (
            format!(
                "Issued {}",
                order["paid_at"].as_str().unwrap_or("")
            ),
            10,
        ),
        (String::new(), 10),
        (
            format!(
                "Seller: {}  Tax ID: {}  {}",
                seller["legal_name"].as_str().unwrap_or(""),
                seller["tax_id"].as_str().unwrap_or(""),
                seller["country"].as_str().unwrap_or("")
            ),
            10,
        ),
        (
            format!(
                "Buyer: {}  Tax ID: {}  {}",
                buyer["legal_name"].as_str().unwrap_or(""),
                buyer["tax_id"].as_str().unwrap_or(""),
                buyer["country"].as_str().unwrap_or("")
            ),
            10,
        ),
        (String::new(), 10),
        (
            format!(
                "{}    {} {}",
                order["plan"].as_str().unwrap_or(""),
                money(order["subtotal_cents"].as_i64().unwrap_or(0)),
                currency
            ),
            11,
        ),
        (
            format!(
                "{}    {} {}",
                order["tax_label"].as_str().unwrap_or("Tax"),
                money(order["tax_cents"].as_i64().unwrap_or(0)),
                currency
            ),
            11,
        ),
        (
            format!(
                "Total    {} {}",
                money(order["amount_cents"].as_i64().unwrap_or(0)),
                currency
            ),
            12,
        ),
        (
            format!(
                "Refunded    {} {}",
                money(order["refunded_cents"].as_i64().unwrap_or(0)),
                currency
            ),
            10,
        ),
    ];
    let mut content = String::new();
    let mut y = 800;
    for (text, size) in lines {
        if !text.is_empty() {
            content.push_str(&format!(
                "BT /F1 {size} Tf 1 0 0 1 50 {y} Tm <{}> Tj ET\n",
                pdf_text(&text)
            ));
        }
        y -= if size >= 13 { 26 } else { 18 };
        if y < 50 {
            return Err("Invoice content does not fit on one page.".into());
        }
    }
    let content_length = content.len();
    let mut pdf = String::from("%PDF-1.4\n");
    let mut offsets = Vec::new();
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 595 842] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>".to_string(),
        format!("<< /Length {content_length} >>\nstream\n{content}endstream"),
        "<< /Type /Font /Subtype /Type0 /BaseFont /STSong-Light /Encoding /Identity-H /DescendantFonts [6 0 R] >>".to_string(),
        "<< /Type /Font /Subtype /CIDFontType0 /BaseFont /STSong-Light /CIDSystemInfo << /Registry (Adobe) /Ordering (GB1) /Supplement 4 >> >>".to_string(),
    ];
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.push_str(&format!("{} 0 obj\n{object}\nendobj\n", index + 1));
    }
    let xref = pdf.len();
    pdf.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1));
    for offset in &offsets {
        pdf.push_str(&format!("{offset:010} 00000 n \n"));
    }
    pdf.push_str(&format!(
        "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
        objects.len() + 1
    ));
    Ok(pdf.into_bytes())
}

fn money(cents: i64) -> String {
    format!("{}.{:02}", cents / 100, (cents % 100).abs())
}

fn escape_html(text: &str) -> String {
    let mut escaped = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '&' => escaped.push_str("&amp;"),
            '<' => escaped.push_str("&lt;"),
            '>' => escaped.push_str("&gt;"),
            '"' => escaped.push_str("&quot;"),
            '\'' => escaped.push_str("&#39;"),
            other => escaped.push(other),
        }
    }
    escaped
}

/// Printable invoice document. It is generated from the frozen order snapshot,
/// so later billing-profile edits cannot change an issued invoice.
fn render_invoice_html(order_id: &str, order: &Value, seller: &Value) -> String {
    let currency = order["currency"].as_str().unwrap_or("");
    let number = format!("INV-{order_id}");
    let buyer = &order["invoice"];
    let seller_name = seller["legal_name"].as_str().unwrap_or("");
    let seller_tax = seller["tax_id"].as_str().unwrap_or("");
    let seller_country = seller["country"].as_str().unwrap_or("");
    let buyer_name = buyer["legal_name"].as_str().unwrap_or("");
    let buyer_tax = buyer["tax_id"].as_str().unwrap_or("");
    let buyer_country = buyer["country"].as_str().unwrap_or("");
    let plan = order["plan"].as_str().unwrap_or("");
    let subtotal = order["subtotal_cents"].as_i64().unwrap_or(0);
    let tax = order["tax_cents"].as_i64().unwrap_or(0);
    let total = order["amount_cents"].as_i64().unwrap_or(subtotal + tax);
    let refunded = order["refunded_cents"].as_i64().unwrap_or(0);
    let tax_label = order["tax_label"].as_str().unwrap_or("Tax");
    let issued_at = order["paid_at"].as_str().unwrap_or("");
    format!(
        "<!doctype html><html lang=\"en\"><head><meta charset=\"utf-8\">\
         <title>{number}</title><style>\
         body{{font-family:Helvetica,Arial,sans-serif;margin:40px;color:#111}}\
         .row{{display:flex;justify-content:space-between;gap:24px}}\
         h1{{font-size:22px;margin:0 0 4px}}\
         table{{width:100%;border-collapse:collapse;margin-top:24px}}\
         th,td{{border-bottom:1px solid #ddd;padding:8px;text-align:left}}\
         td.num,th.num{{text-align:right}}\
         .muted{{color:#666;font-size:12px}}\
         .total{{font-weight:bold;font-size:16px}}\
         </style></head><body>\
         <h1>Invoice {number}</h1>\
         <div class=\"muted\">Issued {issued_at}</div>\
         <div class=\"row\" style=\"margin-top:24px\">\
         <div><strong>Seller</strong><br>{seller_name}<br>\
         Tax ID: {seller_tax}<br>{seller_country}</div>\
         <div><strong>Buyer</strong><br>{buyer_name}<br>\
         Tax ID: {buyer_tax}<br>{buyer_country}</div></div>\
         <table><thead><tr><th>Item</th><th class=\"num\">Amount ({currency})</th></tr></thead>\
         <tbody><tr><td>{plan}</td><td class=\"num\">{subtotal_money}</td></tr>\
         <tr><td>{tax_label}</td><td class=\"num\">{tax_money}</td></tr>\
         <tr class=\"total\"><td>Total</td><td class=\"num\">{total_money}</td></tr>\
         <tr><td>Refunded</td><td class=\"num\">{refunded_money}</td></tr>\
         </tbody></table></body></html>",
        number = escape_html(&number),
        issued_at = escape_html(issued_at),
        seller_name = escape_html(seller_name),
        seller_tax = escape_html(seller_tax),
        seller_country = escape_html(seller_country),
        buyer_name = escape_html(buyer_name),
        buyer_tax = escape_html(buyer_tax),
        buyer_country = escape_html(buyer_country),
        plan = escape_html(plan),
        tax_label = escape_html(tax_label),
        currency = escape_html(currency),
        subtotal_money = money(subtotal),
        tax_money = money(tax),
        total_money = money(total),
        refunded_money = money(refunded),
    )
}

/// A paid order for the plan of a past-due subscription settles the lapse.
///
/// Renewal cannot be charged without a provider token, so the dunning flow asks
/// the tenant to pay an ordinary order. Paying it must recover the subscription
/// instead of only granting tokens.
async fn recover_past_due_subscription(
    pool: &AnyPool,
    tenant_id: &str,
    order_id: &str,
    postgres: bool,
) {
    let plan_id: Option<String> = sqlx::query_scalar(
        "SELECT CAST(plan_id AS TEXT) FROM core_order WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ? LIMIT 1",
    )
    .bind(order_id)
    .bind(tenant_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let Some(plan_id) = plan_id else {
        return;
    };
    let subscription: Option<(String, String)> = sqlx::query_as(
        "SELECT CAST(subscription.id AS TEXT), plan.interval FROM core_subscription subscription JOIN core_plan plan ON CAST(plan.id AS TEXT) = CAST(subscription.plan_id AS TEXT) WHERE CAST(subscription.tenant_id AS TEXT) = ?            AND CAST(subscription.plan_id AS TEXT) = ? AND subscription.status = 'past_due' ORDER BY subscription.created_at DESC LIMIT 1",
    )
    .bind(tenant_id)
    .bind(&plan_id)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let Some((subscription_id, interval)) = subscription else {
        return;
    };
    let days = if interval == "yearly" { 365 } else { 30 };
    let period_end = if postgres {
        format!("current_period_end + INTERVAL '{days} days'")
    } else {
        format!("datetime(current_period_end, '+{days} days')")
    };
    let update = format!(
        "UPDATE core_subscription SET status = 'active',          current_period_start = current_period_end,          current_period_end = {period_end}, cancel_at_period_end = {inactive},          updated_at = CURRENT_TIMESTAMP WHERE CAST(id AS TEXT) = ? AND status = 'past_due'",
        inactive = if postgres { "FALSE" } else { "0" }
    );
    let _ = sqlx::query(sqlx::AssertSqlSafe(update))
        .bind(&subscription_id)
        .execute(pool)
        .await;
    let _ = sqlx::query(
        "UPDATE core_dunningattempt SET status = 'recovered', updated_at = CURRENT_TIMESTAMP          WHERE CAST(subscription_id AS TEXT) = ? AND status <> 'recovered'",
    )
    .bind(&subscription_id)
    .execute(pool)
    .await;
}

fn order_select(state: &AppState, suffix: &str) -> String {
    let paid = timestamp(state, "order_row", "paid_at");
    let created = timestamp(state, "order_row", "created_at");
    let payment = json_text(state, "order_row.payment_instruction");
    format!(
        "SELECT CAST(order_row.id AS TEXT) AS id, CAST(order_row.tenant_id AS TEXT) AS tenant, \
         plan.code AS plan_code, order_row.status, order_row.amount_cents, \
         order_row.refunded_cents, order_row.currency, order_row.channel, \
         order_row.subtotal_cents, order_row.tax_cents, order_row.tax_rate_bps, \
         order_row.tax_label, order_row.invoice_legal_name, order_row.invoice_tax_id, \
         order_row.invoice_country, \
         order_row.provider_trade_no, {paid} AS paid, order_row.idempotency_key, \
         {created} AS created, {payment} AS payment_text FROM core_order order_row \
         JOIN core_plan plan ON CAST(plan.id AS TEXT) = CAST(order_row.plan_id AS TEXT) \
         WHERE CAST(order_row.tenant_id AS TEXT) = ? {suffix}"
    )
}

fn order_payload(row: &sqlx::any::AnyRow) -> Value {
    json!({
        "id": row.try_get::<String, _>("id").unwrap_or_default(),
        "tenant": row.try_get::<String, _>("tenant").unwrap_or_default(),
        "plan": row.try_get::<String, _>("plan_code").unwrap_or_default(),
        "status": row.try_get::<String, _>("status").unwrap_or_default(),
        "amount_cents": row.try_get::<i64, _>("amount_cents").unwrap_or(0),
        "refunded_cents": row.try_get::<i64, _>("refunded_cents").unwrap_or(0),
        "subtotal_cents": row.try_get::<i64, _>("subtotal_cents").unwrap_or(0),
        "tax_cents": row.try_get::<i64, _>("tax_cents").unwrap_or(0),
        "tax_rate_bps": row.try_get::<i64, _>("tax_rate_bps").unwrap_or(0),
        "tax_label": row.try_get::<String, _>("tax_label").unwrap_or_default(),
        "invoice": {
            "legal_name": row.try_get::<String, _>("invoice_legal_name").unwrap_or_default(),
            "tax_id": row.try_get::<String, _>("invoice_tax_id").unwrap_or_default(),
            "country": row.try_get::<String, _>("invoice_country").unwrap_or_default(),
        },
        "currency": row.try_get::<String, _>("currency").unwrap_or_default(),
        "channel": row.try_get::<String, _>("channel").unwrap_or_default(),
        "provider_trade_no": row.try_get::<String, _>("provider_trade_no").unwrap_or_default(),
        "paid_at": row.try_get::<Option<String>, _>("paid").ok().flatten(),
        "idempotency_key": row.try_get::<String, _>("idempotency_key").unwrap_or_default(),
        "created_at": row.try_get::<String, _>("created").unwrap_or_default(),
    })
}

pub async fn get_payment_credentials(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, channel)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    let Some((env_names, slots)) = channel_slots(&channel) else {
        return (StatusCode::NOT_FOUND, Json(json!({"error": {"code": "PAYMENT_CHANNEL_NOT_SUPPORTED", "message": "Unsupported channel.", "details": {}}}))).into_response();
    };
    credentials_report(&state, &channel, &env_names, &slots).await
}

pub async fn put_payment_credentials(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, channel)): Path<(String, String)>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    if !tenant_admin(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return (StatusCode::FORBIDDEN, Json(json!({"error": {"code": "TENANT_ADMIN_REQUIRED", "message": "Tenant owner or admin role is required to change payment credentials.", "details": {}}}))).into_response();
    }
    let Some((env_names, slots)) = channel_slots(&channel) else {
        return (StatusCode::NOT_FOUND, Json(json!({"error": {"code": "PAYMENT_CHANNEL_NOT_SUPPORTED", "message": "Unsupported channel.", "details": {}}}))).into_response();
    };
    let Json(payload) = match body {
        Ok(body) => body,
        Err(_) => return (StatusCode::BAD_REQUEST, Json(json!({"error": {"code": "INVALID_CREDENTIALS", "message": "Request body must be a JSON object.", "details": {}}}))).into_response(),
    };
    let Some(values) = payload.get("values").and_then(Value::as_object) else {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": {"code": "INVALID_CREDENTIALS", "message": "values must be a non-empty object.", "details": {}}}))).into_response();
    };
    if values.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": {"code": "INVALID_CREDENTIALS", "message": "values must be a non-empty object.", "details": {}}}))).into_response();
    }
    let unknown: Vec<&str> = values
        .keys()
        .filter(|slot| !slots.contains(&slot.as_str()))
        .map(String::as_str)
        .collect();
    if !unknown.is_empty() {
        return (StatusCode::BAD_REQUEST, Json(json!({"error": {"code": "INVALID_CREDENTIALS", "message": format!("Unknown slot(s) for {channel}: {}.", unknown.join(", ")), "details": {}}}))).into_response();
    }
    let Some(secret_key) = state.config.platform_secret_key.as_deref() else {
        return unavailable();
    };
    for (slot, value) in values {
        let text = value.as_str().map(str::trim).unwrap_or_default();
        let result = if text.is_empty() {
            sqlx::query("DELETE FROM core_paymentchannelsecret WHERE channel = ? AND slot = ?")
                .bind(&channel)
                .bind(slot)
                .execute(pool)
                .await
                .map(|_| ())
                .map_err(|error| error.to_string())
        } else {
            match seal_credential(secret_key, text) {
                Ok(sealed) => upsert_secret(pool, &state, &channel, slot, &sealed, user.id).await,
                Err(response) => return response,
            }
        };
        if let Err(error) = result {
            return database_error(error);
        }
    }
    if let Some(database_url) = state.config.database_url.as_deref() {
        let metadata =
            json!({"channel": channel, "slots": values.keys().cloned().collect::<Vec<_>>()});
        let event = crate::audit::AuditEvent {
            tenant_id: Some(&tenant_id),
            project_id: None,
            event_type: "billing.payment.credentials",
            resource_type: "payment_channel",
            resource_id: &channel,
            outcome: "success",
            actor_id: Some(user.id),
            request_id: "",
            remote_addr: None,
            user_agent: "",
            metadata,
        };
        if let Err(error) = crate::audit::record_event(pool, database_url, event).await {
            tracing::error!(%error, "rust billing api could not append the credential audit event");
            return unavailable();
        }
    }
    credentials_report(&state, &channel, &env_names, &slots).await
}

pub async fn verify_payment_credentials(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, channel)): Path<(String, String)>,
    Query(params): Query<std::collections::BTreeMap<String, String>>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    if !tenant_admin(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return (StatusCode::FORBIDDEN, Json(json!({"error": {"code": "TENANT_ADMIN_REQUIRED", "message": "Tenant owner or admin role is required to verify payment credentials.", "details": {}}}))).into_response();
    }
    if params.get("probe").map(String::as_str) == Some("1") {
        return match crate::payments::probe_channel(&state, &channel).await {
            Ok(()) => Json(json!({
                "channel": channel,
                "valid": true,
                "probe": true,
                "issues": [],
            }))
            .into_response(),
            Err(error) => (
                StatusCode::BAD_GATEWAY,
                Json(json!({"error": {"code": error.code, "message": error.message, "probe": true, "details": {}}})),
            )
                .into_response(),
        };
    }
    match crate::payments::validate_configuration(&state, &channel).await {
        Ok(issues) => Json(json!({
            "channel": channel,
            "valid": issues.is_empty(),
            "issues": issues,
        }))
        .into_response(),
        Err(error) if error.code == "PAYMENT_CHANNEL_NOT_SUPPORTED" => (
            StatusCode::NOT_FOUND,
            Json(json!({"error": {"code": error.code, "message": error.message, "details": {}}})),
        )
            .into_response(),
        Err(error) if error.code == "PAYMENT_PROVIDER_NOT_CONFIGURED" => (
            StatusCode::CONFLICT,
            Json(json!({"error": {"code": error.code, "message": error.message, "details": {}}})),
        )
            .into_response(),
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({"error": {"code": error.code, "message": error.message, "details": {}}})),
        )
            .into_response(),
    }
}

async fn credentials_report(
    state: &AppState,
    channel: &str,
    env_names: &[&str],
    slots: &[&str],
) -> Response {
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let rows = sqlx::query_scalar::<_, String>(
        "SELECT slot FROM core_paymentchannelsecret WHERE channel = ?",
    )
    .bind(channel)
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let mut filled: Vec<String> = rows;
    for (index, env_name) in env_names.iter().enumerate() {
        if std::env::var(env_name)
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
        {
            if let Some(slot) = slots.get(index) {
                filled.push((*slot).to_string());
            }
        }
    }
    filled.sort();
    filled.dedup();
    let missing: Vec<String> = slots
        .iter()
        .filter(|slot| !filled.iter().any(|filled_slot| filled_slot == *slot))
        .map(|slot| (*slot).to_string())
        .collect();
    Json(json!({
        "channel": channel,
        "required": slots,
        "slots": slots,
        "filled": filled,
        "missing": missing,
        "configured": missing.is_empty(),
    }))
    .into_response()
}

fn channel_slots(channel: &str) -> Option<(Vec<&'static str>, Vec<&'static str>)> {
    match channel {
        "alipay" => Some((
            vec![
                "ALIPAY_APP_ID",
                "ALIPAY_PRIVATE_KEY",
                "ALIPAY_PUBLIC_KEY",
                "ALIPAY_NOTIFY_URL",
            ],
            vec!["app_id", "private_key", "public_key", "notify_url"],
        )),
        "wechat" => Some((
            vec![
                "WECHATPAY_APPID",
                "WECHATPAY_MCHID",
                "WECHATPAY_API_V3_KEY",
                "WECHATPAY_CERT_SERIAL_NO",
                "WECHATPAY_PRIVATE_KEY",
                "WECHATPAY_PLATFORM_CERT",
                "WECHATPAY_NOTIFY_URL",
            ],
            vec![
                "appid",
                "mchid",
                "api_v3_key",
                "serial_no",
                "private_key",
                "platform_cert",
                "notify_url",
            ],
        )),
        _ => None,
    }
}

pub(crate) async fn tenant_admin(
    pool: &AnyPool,
    tenant_id: &str,
    user_id: i64,
) -> Result<bool, String> {
    let role = sqlx::query_scalar::<_, String>(
        "SELECT role FROM core_tenantmembership \
         WHERE CAST(tenant_id AS TEXT) = ? AND user_id = ? LIMIT 1",
    )
    .bind(tenant_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(matches!(role.as_deref(), Some("owner") | Some("admin")))
}

fn seal_credential(secret_key: &str, plaintext: &str) -> Result<String, Response> {
    let scope = b"payment-channel-secret";
    let key_bytes = sha2::Sha256::digest(format!("payment-channel-secret:{secret_key}").as_bytes());
    let cipher = Aes256Gcm::new_from_slice(&key_bytes)
        .map_err(|_| database_error("invalid payment credential key".to_string()))?;
    let uuid = uuid::Uuid::new_v4();
    let nonce_bytes = &uuid.as_bytes()[..12];
    let nonce = Nonce::from_slice(nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext.as_bytes(),
                aad: scope,
            },
        )
        .map_err(|_| database_error("failed to seal the payment credential".to_string()))?;
    let mut blob = nonce_bytes.to_vec();
    blob.extend_from_slice(&ciphertext);
    Ok(base64::engine::general_purpose::URL_SAFE.encode(blob))
}

async fn upsert_secret(
    pool: &AnyPool,
    state: &AppState,
    channel: &str,
    slot: &str,
    sealed: &str,
    user_id: i64,
) -> Result<(), String> {
    let now = if is_postgres(state) {
        "NOW()".to_string()
    } else {
        "datetime('now')".to_string()
    };
    let update = format!(
        "UPDATE core_paymentchannelsecret SET sealed_value = ?, updated_by_id = ?, updated_at = {now} \
         WHERE channel = ? AND slot = ?"
    );
    let updated = sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
        .bind(sealed)
        .bind(user_id)
        .bind(channel)
        .bind(slot)
        .execute(pool)
        .await
        .map_err(|error| error.to_string())?
        .rows_affected();
    if updated > 0 {
        return Ok(());
    }
    let insert = format!(
        "INSERT INTO core_paymentchannelsecret (id, channel, slot, sealed_value, updated_by_id, updated_at) \
         VALUES (?, ?, ?, ?, ?, {now})"
    );
    sqlx::query(sqlx::AssertSqlSafe((insert).to_string()))
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(channel)
        .bind(slot)
        .bind(sealed)
        .bind(user_id)
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|error| error.to_string())
}

pub async fn start_subscription_trial(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    if !tenant_admin(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return admin_required();
    }
    let Json(payload) = match body {
        Ok(body) => body,
        Err(_) => {
            return subscription_error(
                "SUBSCRIPTION_PLAN_REQUIRED",
                "plan_code is required.",
                400,
                json!({}),
            )
        }
    };
    let plan_code = payload
        .get("plan_code")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .trim()
        .to_string();
    if plan_code.is_empty() {
        return subscription_error(
            "SUBSCRIPTION_PLAN_REQUIRED",
            "plan_code is required.",
            400,
            json!({}),
        );
    }
    let plan = match plan_row(pool, &plan_code).await {
        Ok(plan) => plan,
        Err(response) => return response,
    };
    let Some(plan) = plan else {
        return not_found();
    };
    if !plan.active {
        return subscription_error(
            "SUBSCRIPTION_PLAN_UNAVAILABLE",
            "The selected plan is not available.",
            400,
            json!({}),
        );
    }
    if plan.trial_days <= 0 {
        return subscription_error(
            "SUBSCRIPTION_PLAN_NO_TRIAL",
            "The selected plan does not offer a free trial.",
            400,
            json!({"plan_code": plan.code}),
        );
    }
    let active = sqlx::query_scalar::<_, String>(
        "SELECT CAST(id AS TEXT) FROM core_subscription WHERE CAST(tenant_id AS TEXT) = ? \
         AND status IN ('trialing', 'active', 'past_due') ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&tenant_id)
    .fetch_optional(pool)
    .await;
    match active {
        Ok(Some(existing)) => {
            let existing_status = sqlx::query_scalar::<_, String>(
                "SELECT status FROM core_subscription WHERE CAST(id AS TEXT) = ? LIMIT 1",
            )
            .bind(&existing)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten()
            .unwrap_or_default();
            return subscription_error(
                "SUBSCRIPTION_ALREADY_ACTIVE",
                "The tenant already has an active subscription.",
                409,
                json!({"existing_subscription": existing, "existing_status": existing_status}),
            );
        }
        Ok(None) => {}
        Err(error) => return database_error(error.to_string()),
    }
    let now = chrono::Utc::now();
    let start = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let end = (now + chrono::Duration::days(plan.trial_days))
        .format("%Y-%m-%d %H:%M:%S")
        .to_string();
    let subscription_id = uuid::Uuid::new_v4().to_string();
    let insert = if is_postgres(&state) {
        "INSERT INTO core_subscription (id, tenant_id, plan_id, status, started_at, current_period_start, current_period_end, cancel_at_period_end, renewal_mode, created_at, updated_at) VALUES (?, ?, ?, 'trialing', ?::timestamptz, ?::timestamptz, ?::timestamptz, FALSE, 'manual', NOW(), NOW())"
    } else {
        "INSERT INTO core_subscription (id, tenant_id, plan_id, status, started_at, current_period_start, current_period_end, cancel_at_period_end, renewal_mode, created_at, updated_at) VALUES (?, ?, ?, 'trialing', ?, ?, ?, 0, 'manual', datetime('now'), datetime('now'))"
    };
    if let Err(error) = sqlx::query(insert)
        .bind(&subscription_id)
        .bind(&tenant_id)
        .bind(&plan.id)
        .bind(&start)
        .bind(&start)
        .bind(&end)
        .execute(pool)
        .await
    {
        return database_error(error.to_string());
    }
    if let Err(response) =
        set_budget_limits(&state, &tenant_id, plan.quota_daily, plan.quota_monthly).await
    {
        return response;
    }
    let metadata = json!({"plan_code": plan.code, "trial_days": plan.trial_days});
    if let Err(response) = append_billing_audit(
        &state,
        &tenant_id,
        "billing.subscription.trial_started",
        "subscription",
        &subscription_id,
        user.id,
        metadata,
    )
    .await
    {
        return response;
    }
    match subscription_payload(&state, pool, &subscription_id).await {
        Ok(Value::Null) => not_found(),
        Ok(value) => (StatusCode::CREATED, Json(json!({"subscription": value}))).into_response(),
        Err(response) => response,
    }
}

pub async fn cancel_subscription(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    if !tenant_admin(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return admin_required();
    }
    let mode = body
        .ok()
        .and_then(|Json(value)| {
            value
                .get("mode")
                .and_then(Value::as_str)
                .map(str::trim)
                .map(str::to_string)
        })
        .filter(|mode| !mode.is_empty())
        .unwrap_or_else(|| "period_end".to_string());
    if mode != "immediate" && mode != "period_end" {
        return subscription_error(
            "SUBSCRIPTION_CANCEL_MODE_INVALID",
            "Cancel mode must be 'immediate' or 'period_end'.",
            400,
            json!({"mode": [mode]}),
        );
    }
    let subscription = match latest_subscription(&state, pool, &tenant_id).await {
        Ok(Some(subscription)) => subscription,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error.to_string()),
    };
    if subscription.status == "cancelled" || subscription.status == "expired" {
        return subscription_error(
            "SUBSCRIPTION_INVALID_TRANSITION",
            &format!(
                "Subscription in status {} cannot be cancelled.",
                subscription.status
            ),
            409,
            json!({"status": subscription.status}),
        );
    }
    let now_expr = if is_postgres(&state) {
        "NOW()"
    } else {
        "datetime('now')"
    };
    if mode == "immediate" {
        let sql = format!(
            "UPDATE core_subscription SET status = 'cancelled', updated_at = {now_expr} \
             WHERE CAST(id AS TEXT) = ?"
        );
        if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
            .bind(&subscription.id)
            .execute(pool)
            .await
        {
            return database_error(error.to_string());
        }
    } else {
        let sql = format!(
            "UPDATE core_subscription SET cancel_at_period_end = {} , updated_at = {now_expr} \
             WHERE CAST(id AS TEXT) = ?",
            if is_postgres(&state) { "TRUE" } else { "1" }
        );
        if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
            .bind(&subscription.id)
            .execute(pool)
            .await
        {
            return database_error(error.to_string());
        }
    }
    let cancel_pending = format!(
        "UPDATE core_subscriptionplanchange SET status = 'cancelled', updated_at = {now_expr} \
         WHERE CAST(subscription_id AS TEXT) = ? AND status = 'scheduled'"
    );
    let _ = sqlx::query(sqlx::AssertSqlSafe(cancel_pending))
        .bind(&subscription.id)
        .execute(pool)
        .await;
    let event_type = if mode == "immediate" {
        "billing.subscription.cancelled_immediately"
    } else {
        "billing.subscription.cancel_at_period_end"
    };
    let metadata = if mode == "immediate" {
        json!({"plan_code": subscription.plan_code})
    } else {
        json!({"plan_code": subscription.plan_code, "effective_at": subscription.current_period_end})
    };
    if let Err(response) = append_billing_audit(
        &state,
        &tenant_id,
        event_type,
        "subscription",
        &subscription.id,
        user.id,
        metadata,
    )
    .await
    {
        return response;
    }
    match subscription_payload(&state, pool, &subscription.id).await {
        Ok(Value::Null) => not_found(),
        Ok(value) => Json(json!({"subscription": value})).into_response(),
        Err(response) => response,
    }
}

pub async fn resume_subscription(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    if !tenant_admin(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return admin_required();
    }
    let subscription = match latest_subscription(&state, pool, &tenant_id).await {
        Ok(Some(subscription)) => subscription,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error.to_string()),
    };
    if subscription.status == "cancelled" || subscription.status == "expired" {
        return subscription_error(
            "SUBSCRIPTION_INVALID_TRANSITION",
            &format!(
                "Subscription in status {} cannot be resumed.",
                subscription.status
            ),
            409,
            json!({"status": subscription.status}),
        );
    }
    if !subscription.cancel_at_period_end {
        return subscription_error(
            "SUBSCRIPTION_NOT_SCHEDULED_FOR_CANCEL",
            "This subscription is not scheduled for cancellation.",
            409,
            json!({"status": subscription.status}),
        );
    }
    let now_expr = if is_postgres(&state) {
        "NOW()"
    } else {
        "datetime('now')"
    };
    let sql = format!(
        "UPDATE core_subscription SET cancel_at_period_end = {}, updated_at = {now_expr} \
         WHERE CAST(id AS TEXT) = ?",
        if is_postgres(&state) { "FALSE" } else { "0" }
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&subscription.id)
        .execute(pool)
        .await
    {
        return database_error(error.to_string());
    }
    let metadata = json!({"plan_code": subscription.plan_code, "current_period_end": subscription.current_period_end});
    if let Err(response) = append_billing_audit(
        &state,
        &tenant_id,
        "billing.subscription.resume_scheduled_cancel",
        "subscription",
        &subscription.id,
        user.id,
        metadata,
    )
    .await
    {
        return response;
    }
    match subscription_payload(&state, pool, &subscription.id).await {
        Ok(Value::Null) => not_found(),
        Ok(value) => Json(json!({"subscription": value})).into_response(),
        Err(response) => response,
    }
}

pub async fn change_subscription(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    body: Result<Json<Value>, axum::extract::rejection::JsonRejection>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    if !tenant_admin(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return admin_required();
    }
    let Json(payload) = match body {
        Ok(body) => body,
        Err(_) => {
            return subscription_error(
                "SUBSCRIPTION_PLAN_REQUIRED",
                "A JSON body with plan_code is required.",
                400,
                json!({"plan_code": ["required"]}),
            )
        }
    };
    let plan_code = payload
        .get("plan_code")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if plan_code.is_empty() {
        return subscription_error(
            "SUBSCRIPTION_PLAN_REQUIRED",
            "plan_code is required.",
            400,
            json!({"plan_code": ["required"]}),
        );
    }
    let subscription = match latest_subscription(&state, pool, &tenant_id).await {
        Ok(Some(subscription)) => subscription,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error.to_string()),
    };
    if subscription.status == "cancelled" || subscription.status == "expired" {
        return subscription_error(
            "SUBSCRIPTION_INVALID_TRANSITION",
            &format!(
                "Subscription in status {} cannot change plan.",
                subscription.status
            ),
            409,
            json!({"status": subscription.status}),
        );
    }
    let current = match plan_row(pool, &subscription.plan_code).await {
        Ok(Some(plan)) => plan,
        Ok(None) => return not_found(),
        Err(response) => return response,
    };
    let target = match plan_row(pool, &plan_code).await {
        Ok(Some(plan)) if plan.active => plan,
        Ok(_) => {
            return subscription_error(
                "SUBSCRIPTION_PLAN_NOT_FOUND",
                "The target plan is not available.",
                404,
                json!({"plan_code": plan_code}),
            )
        }
        Err(response) => return response,
    };
    if target.code == current.code {
        return subscription_error(
            "SUBSCRIPTION_PLAN_UNCHANGED",
            "The subscription already uses this plan.",
            409,
            json!({"plan_code": plan_code}),
        );
    }
    let current_price = match plan_price(pool, &current.id).await {
        Ok(price) => price,
        Err(response) => return response,
    };
    let target_price = match plan_price(pool, &target.id).await {
        Ok(price) => price,
        Err(response) => return response,
    };
    let now_expr = if is_postgres(&state) {
        "NOW()"
    } else {
        "datetime('now')"
    };
    if target_price > current_price {
        let order_id = payload
            .get("order_id")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string();
        if order_id.is_empty() {
            return subscription_error(
                "SUBSCRIPTION_UPGRADE_ORDER_REQUIRED",
                "An upgrade requires a paid order for the target plan.",
                409,
                json!({"plan_code": target.code}),
            );
        }
        let order = sqlx::query(
            "SELECT status, CAST(plan_id AS TEXT) AS plan_id FROM core_order \
             WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ? LIMIT 1",
        )
        .bind(&order_id)
        .bind(&tenant_id)
        .fetch_optional(pool)
        .await;
        let order = match order {
            Ok(Some(order)) => order,
            Ok(None) => {
                return subscription_error(
                    "SUBSCRIPTION_UPGRADE_ORDER_REQUIRED",
                    "The referenced order does not belong to this tenant.",
                    409,
                    json!({"order_id": order_id}),
                )
            }
            Err(error) => return database_error(error.to_string()),
        };
        let order_status: String = order.try_get("status").unwrap_or_default();
        let order_plan: String = order.try_get("plan_id").unwrap_or_default();
        if order_status != "paid" || order_plan != target.id {
            return subscription_error(
                "SUBSCRIPTION_UPGRADE_ORDER_REQUIRED",
                "The referenced order is not a paid order for the target plan.",
                409,
                json!({"order_id": order_id, "status": order_status}),
            );
        }
        let update = format!(
            "UPDATE core_subscription SET plan_id = ?, status = 'active', \
             cancel_at_period_end = {}, updated_at = {now_expr} WHERE CAST(id AS TEXT) = ?",
            if is_postgres(&state) { "FALSE" } else { "0" }
        );
        if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
            .bind(&target.id)
            .bind(&subscription.id)
            .execute(pool)
            .await
        {
            return database_error(error.to_string());
        }
        let budget = format!(
            "UPDATE core_tenanttokenbudget SET \
             monthly_limit = CASE WHEN monthly_limit < ? THEN ? ELSE monthly_limit END, \
             daily_limit = CASE WHEN daily_limit < ? THEN ? ELSE daily_limit END, \
             updated_at = {now_expr} WHERE CAST(tenant_id AS TEXT) = ?"
        );
        let _ = sqlx::query(sqlx::AssertSqlSafe((budget).to_string()))
            .bind(target.quota_monthly)
            .bind(target.quota_monthly)
            .bind(target.quota_daily)
            .bind(target.quota_daily)
            .bind(&tenant_id)
            .execute(pool)
            .await;
        let _ = sqlx::query(
            "DELETE FROM core_subscriptionplanchange \
             WHERE CAST(subscription_id AS TEXT) = ?",
        )
        .bind(&subscription.id)
        .execute(pool)
        .await;
        if let Err(response) = append_billing_audit(
            &state,
            &tenant_id,
            "billing.subscription.upgraded",
            "subscription",
            &subscription.id,
            user.id,
            json!({"from": current.code, "to": target.code, "order_id": order_id}),
        )
        .await
        {
            return response;
        }
    } else {
        let Some(effective_at) = subscription.current_period_end.clone() else {
            return subscription_error(
                "SUBSCRIPTION_PERIOD_UNKNOWN",
                "The current period end is unknown; cannot schedule a downgrade.",
                409,
                json!({}),
            );
        };
        let id = uuid::Uuid::new_v4().simple().to_string();
        let upsert = format!(
            "INSERT INTO core_subscriptionplanchange \
             (id, subscription_id, tenant_id, target_plan_id, status, effective_at, \
              created_by_id, created_at, updated_at) \
             VALUES (?, ?, ?, ?, 'scheduled', ?, ?, {now_expr}, {now_expr}) \
             ON CONFLICT (subscription_id) DO UPDATE SET target_plan_id = excluded.target_plan_id, \
             status = 'scheduled', effective_at = excluded.effective_at, \
             created_by_id = excluded.created_by_id, updated_at = {now_expr}"
        );
        if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((upsert).to_string()))
            .bind(&id)
            .bind(&subscription.id)
            .bind(&tenant_id)
            .bind(&target.id)
            .bind(&effective_at)
            .bind(user.id)
            .execute(pool)
            .await
        {
            return database_error(error.to_string());
        }
        let update = format!(
            "UPDATE core_subscription SET cancel_at_period_end = {}, \
             updated_at = {now_expr} WHERE CAST(id AS TEXT) = ?",
            if is_postgres(&state) { "FALSE" } else { "0" }
        );
        let _ = sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
            .bind(&subscription.id)
            .execute(pool)
            .await;
        if let Err(response) = append_billing_audit(
            &state,
            &tenant_id,
            "billing.subscription.downgrade_scheduled",
            "subscription",
            &subscription.id,
            user.id,
            json!({"from": current.code, "to": target.code, "effective_at": effective_at}),
        )
        .await
        {
            return response;
        }
    }
    match subscription_payload(&state, pool, &subscription.id).await {
        Ok(Value::Null) => not_found(),
        Ok(value) => Json(json!({"subscription": value})).into_response(),
        Err(response) => response,
    }
}

async fn plan_price(pool: &AnyPool, plan_id: &str) -> Result<i64, Response> {
    let row = sqlx::query("SELECT price_cents FROM core_plan WHERE CAST(id AS TEXT) = ? LIMIT 1")
        .bind(plan_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| database_error(error.to_string()))?;
    Ok(row
        .and_then(|row| row.try_get::<i64, _>("price_cents").ok())
        .unwrap_or(0))
}

pub async fn settle_subscriptions(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    if !tenant_admin(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return admin_required();
    }
    let now = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let grace_days = std::env::var("BILLING_GRACE_DAYS")
        .ok()
        .and_then(|value| value.trim().parse::<i64>().ok())
        .map(|value| value.clamp(0, 30))
        .unwrap_or(3);
    let period_end_text = timestamp(&state, "subscription", "current_period_end");
    let rows_sql = format!(
        "SELECT CAST(subscription.id AS TEXT) AS id, \
         CAST(subscription.plan_id AS TEXT) AS plan_id, subscription.status, \
         subscription.renewal_mode, {period_end_text} AS period_end_text, \
         CAST(subscription.cancel_at_period_end AS INTEGER) AS cancel_int \
         FROM core_subscription subscription \
         WHERE CAST(subscription.tenant_id AS TEXT) = ? \
         AND subscription.status IN ('trialing', 'active', 'past_due') \
         AND subscription.current_period_end <= ? ORDER BY subscription.created_at ASC"
    );
    let rows = match sqlx::query(sqlx::AssertSqlSafe(rows_sql))
        .bind(&tenant_id)
        .bind(&now)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => return database_error(error.to_string()),
    };
    let mut settled = Vec::new();
    for row in rows {
        let id: String = row.try_get("id").unwrap_or_default();
        let plan_id: String = row.try_get("plan_id").unwrap_or_default();
        let cancel = row.try_get::<i64, _>("cancel_int").unwrap_or(0) != 0;
        let status: String = row.try_get("status").unwrap_or_default();
        let renewal_mode: String = row.try_get("renewal_mode").unwrap_or_default();
        let period_end_text: Option<String> = row.try_get("period_end_text").ok();
        if !cancel {
            let effective_compare = if is_postgres(&state) {
                "effective_at <= ?"
            } else {
                "datetime(effective_at) <= datetime(?)"
            };
            let pending_sql = format!(
                "SELECT CAST(target_plan_id AS TEXT) AS target_plan_id \
                 FROM core_subscriptionplanchange \
                 WHERE CAST(subscription_id AS TEXT) = ? AND status = 'scheduled' \
                   AND {effective_compare} LIMIT 1"
            );
            let pending = sqlx::query(sqlx::AssertSqlSafe(pending_sql))
                .bind(&id)
                .bind(&now)
                .fetch_optional(pool)
                .await
                .ok()
                .flatten();
            if let Some(pending) = pending {
                let target_plan_id: String = pending.try_get("target_plan_id").unwrap_or_default();
                let plan = match plan_limits(pool, &target_plan_id).await {
                    Ok(Some(plan)) => plan,
                    Ok(None) => continue,
                    Err(error) => return database_error(error),
                };
                if let Err(response) = set_budget_limits(
                    &state,
                    &tenant_id,
                    plan.quota_daily_expired,
                    plan.quota_monthly_expired,
                )
                .await
                {
                    return response;
                }
                let period_days = sqlx::query_scalar::<_, String>(
                    "SELECT interval FROM core_plan WHERE CAST(id AS TEXT) = ? LIMIT 1",
                )
                .bind(&target_plan_id)
                .fetch_optional(pool)
                .await
                .ok()
                .flatten()
                .map(|interval| if interval == "yearly" { 365 } else { 30 })
                .unwrap_or(30);
                let interval = if is_postgres(&state) {
                    format!("current_period_end + INTERVAL '{period_days} days'")
                } else {
                    format!("datetime(current_period_end, '+{period_days} days')")
                };
                let apply = format!(
                    "UPDATE core_subscription SET plan_id = ?, status = 'active', \
                     current_period_start = current_period_end, \
                     current_period_end = {interval}, cancel_at_period_end = {}, \
                     updated_at = ? WHERE CAST(id AS TEXT) = ?",
                    if is_postgres(&state) { "FALSE" } else { "0" }
                );
                if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((apply).to_string()))
                    .bind(&target_plan_id)
                    .bind(&now)
                    .bind(&id)
                    .execute(pool)
                    .await
                {
                    return database_error(error.to_string());
                }
                let mark = "UPDATE core_subscriptionplanchange SET status = 'applied', \
                            updated_at = ? WHERE CAST(subscription_id AS TEXT) = ? \
                            AND status = 'scheduled'";
                let _ = sqlx::query(sqlx::AssertSqlSafe((mark).to_string()))
                    .bind(&now)
                    .bind(&id)
                    .execute(pool)
                    .await;
                if let Err(response) = append_billing_audit(
                    &state,
                    &tenant_id,
                    "billing.subscription.downgraded",
                    "subscription",
                    &id,
                    user.id,
                    json!({"plan_code": plan.code, "effective_at": now}),
                )
                .await
                {
                    return response;
                }
                continue;
            }
            // Automatic renewal cannot be charged without a provider-confirmed
            // payment, so the first lapse moves the subscription into past_due
            // and opens a dunning attempt while the grace window runs.
            if renewal_mode == "auto" && status != "past_due" {
                let now_dt = db_time(&now).unwrap_or_else(chrono::Utc::now);
                let end_dt = period_end_text
                    .as_deref()
                    .and_then(db_time)
                    .unwrap_or(now_dt);
                let expired_grace = now_dt > end_dt + chrono::Duration::days(grace_days);
                if !expired_grace {
                    if let Err(error) = mark_past_due(pool, &id, &now).await {
                        return database_error(error);
                    }
                    if let Err(error) = open_dunning_attempt(
                        &state,
                        pool,
                        &tenant_id,
                        &id,
                        None,
                        "auto_renewal_uncollected",
                        end_dt + chrono::Duration::days(grace_days),
                    )
                    .await
                    {
                        return database_error(error);
                    }
                    if let Err(response) = append_billing_audit(
                        &state,
                        &tenant_id,
                        "billing.subscription.past_due",
                        "subscription",
                        &id,
                        user.id,
                        json!({
                            "grace_days": grace_days,
                            "grace_ends_at": (end_dt + chrono::Duration::days(grace_days)).format("%Y-%m-%d %H:%M:%S").to_string(),
                        }),
                    )
                    .await
                    {
                        return response;
                    }
                    continue;
                }
            }
            if status == "past_due" && renewal_mode == "auto" {
                let now_dt = db_time(&now).unwrap_or_else(chrono::Utc::now);
                let end_dt = period_end_text
                    .as_deref()
                    .and_then(db_time)
                    .unwrap_or(now_dt);
                if now_dt <= end_dt + chrono::Duration::days(grace_days) {
                    continue;
                }
            }
        }
        if status == "past_due" {
            let _ = sqlx::query(
                "UPDATE core_dunningattempt SET status = 'failed', updated_at = ? \
                 WHERE CAST(subscription_id AS TEXT) = ? AND status <> 'recovered'",
            )
            .bind(&now)
            .bind(&id)
            .execute(pool)
            .await;
            if let Err(response) = append_billing_audit(
                &state,
                &tenant_id,
                "billing.subscription.dunning_exhausted",
                "subscription",
                &id,
                user.id,
                json!({"grace_days": grace_days}),
            )
            .await
            {
                return response;
            }
        }
        let target = if cancel { "cancelled" } else { "expired" };
        let plan = match plan_limits(pool, &plan_id).await {
            Ok(Some(plan)) => plan,
            Ok(None) => continue,
            Err(error) => return database_error(error),
        };
        let previous = sqlx::query(
            "SELECT COALESCE(daily_limit, 0) AS daily_limit, \
             COALESCE(monthly_limit, 0) AS monthly_limit FROM core_tenanttokenbudget \
             WHERE CAST(tenant_id AS TEXT) = ? LIMIT 1",
        )
        .bind(&tenant_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
        let previous_daily = previous
            .as_ref()
            .and_then(|row| row.try_get::<i64, _>("daily_limit").ok())
            .unwrap_or(0);
        let previous_monthly = previous
            .as_ref()
            .and_then(|row| row.try_get::<i64, _>("monthly_limit").ok())
            .unwrap_or(0);
        if let Err(response) = set_budget_limits(
            &state,
            &tenant_id,
            plan.quota_daily_expired,
            plan.quota_monthly_expired,
        )
        .await
        {
            return response;
        }
        let update = format!(
            "UPDATE core_subscription SET status = '{}', updated_at = {} WHERE CAST(id AS TEXT) = ?",
            target,
            if is_postgres(&state) { "NOW()" } else { "datetime('now')" }
        );
        if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
            .bind(&id)
            .execute(pool)
            .await
        {
            return database_error(error.to_string());
        }
        let event_type = if cancel {
            "billing.subscription.cancelled_at_period_end"
        } else {
            "billing.subscription.expired"
        };
        let metadata = json!({
            "plan_code": plan.code,
            "previous_daily_limit": previous_daily,
            "previous_monthly_limit": previous_monthly,
            "daily_limit": plan.quota_daily_expired,
            "monthly_limit": plan.quota_monthly_expired,
        });
        if let Err(response) = append_billing_audit(
            &state,
            &tenant_id,
            event_type,
            "subscription",
            &id,
            user.id,
            metadata,
        )
        .await
        {
            return response;
        }
        if let Ok(value) = subscription_payload(&state, pool, &id).await {
            settled.push(value);
        }
    }
    Json(json!({"count": settled.len(), "settled": settled})).into_response()
}

struct PlanRow {
    id: String,
    code: String,
    active: bool,
    trial_days: i64,
    quota_daily: i64,
    quota_monthly: i64,
}

struct PlanLimits {
    code: String,
    quota_daily_expired: i64,
    quota_monthly_expired: i64,
}

struct SubscriptionRow {
    id: String,
    plan_code: String,
    status: String,
    cancel_at_period_end: bool,
    current_period_end: Option<String>,
}

async fn plan_row(pool: &AnyPool, code: &str) -> Result<Option<PlanRow>, Response> {
    let row = sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, code, CAST(active AS INTEGER) AS active_int, trial_days, \
         token_quota_daily, token_quota_monthly FROM core_plan WHERE code = ? LIMIT 1",
    )
    .bind(code)
    .fetch_optional(pool)
    .await
    .map_err(|error| database_error(error.to_string()))?;
    Ok(row.map(|row| PlanRow {
        id: row.try_get::<String, _>("id").unwrap_or_default(),
        code: row.try_get::<String, _>("code").unwrap_or_default(),
        active: row.try_get::<i64, _>("active_int").unwrap_or(0) != 0,
        trial_days: row.try_get::<i64, _>("trial_days").unwrap_or(0),
        quota_daily: row.try_get::<i64, _>("token_quota_daily").unwrap_or(0),
        quota_monthly: row.try_get::<i64, _>("token_quota_monthly").unwrap_or(0),
    }))
}

async fn plan_limits(pool: &AnyPool, plan_id: &str) -> Result<Option<PlanLimits>, String> {
    let row = sqlx::query(
        "SELECT code, token_quota_daily_expired, token_quota_monthly_expired FROM core_plan \
         WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(plan_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(row.map(|row| PlanLimits {
        code: row.try_get::<String, _>("code").unwrap_or_default(),
        quota_daily_expired: row
            .try_get::<i64, _>("token_quota_daily_expired")
            .unwrap_or(0),
        quota_monthly_expired: row
            .try_get::<i64, _>("token_quota_monthly_expired")
            .unwrap_or(0),
    }))
}

async fn latest_subscription(
    state: &AppState,
    pool: &AnyPool,
    tenant_id: &str,
) -> Result<Option<SubscriptionRow>, String> {
    let period_end = timestamp(state, "subscription", "current_period_end");
    let sql = format!(
        "SELECT CAST(subscription.id AS TEXT) AS id, plan.code AS plan_code, subscription.status, \
         CAST(subscription.cancel_at_period_end AS INTEGER) AS cancel_int, \
         {period_end} AS period_end FROM core_subscription subscription \
         JOIN core_plan plan ON CAST(plan.id AS TEXT) = CAST(subscription.plan_id AS TEXT) \
         WHERE CAST(subscription.tenant_id AS TEXT) = ? ORDER BY subscription.created_at DESC LIMIT 1"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(tenant_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(row.map(|row| SubscriptionRow {
        id: row.try_get::<String, _>("id").unwrap_or_default(),
        plan_code: row.try_get::<String, _>("plan_code").unwrap_or_default(),
        status: row.try_get::<String, _>("status").unwrap_or_default(),
        cancel_at_period_end: row.try_get::<i64, _>("cancel_int").unwrap_or(0) != 0,
        current_period_end: raw_timestamp(&row, "period_end"),
    }))
}

async fn subscription_payload(
    state: &AppState,
    pool: &AnyPool,
    id: &str,
) -> Result<Value, Response> {
    let started = timestamp(state, "subscription", "started_at");
    let period_start = timestamp(state, "subscription", "current_period_start");
    let period_end = timestamp(state, "subscription", "current_period_end");
    let sql = format!(
        "SELECT CAST(subscription.id AS TEXT) AS id, plan.code AS plan_code, subscription.status, \
         {started} AS started, {period_start} AS period_start, {period_end} AS period_end, \
         CAST(subscription.cancel_at_period_end AS INTEGER) AS cancel_int, \
         subscription.renewal_mode FROM core_subscription subscription \
         JOIN core_plan plan ON CAST(plan.id AS TEXT) = CAST(subscription.plan_id AS TEXT) \
         WHERE CAST(subscription.id AS TEXT) = ? LIMIT 1"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(|error| database_error(error.to_string()))?;
    let Some(row) = row else {
        return Ok(Value::Null);
    };
    let started_at: Option<String> = row.try_get("started").ok();
    let period_start_at: Option<String> = row.try_get("period_start").ok();
    let period_end_at: Option<String> = row.try_get("period_end").ok();
    let cancel = row.try_get::<i64, _>("cancel_int").unwrap_or(0) != 0;
    let pending = pending_plan_change(pool, id).await.unwrap_or(None);
    Ok(json!({
        "id": row.try_get::<String, _>("id").unwrap_or_default(),
        "plan": row.try_get::<String, _>("plan_code").unwrap_or_default(),
        "status": row.try_get::<String, _>("status").unwrap_or_default(),
        "started_at": started_at.as_deref().map(normalize_timestamp),
        "current_period_start": period_start_at.as_deref().map(normalize_timestamp),
        "current_period_end": period_end_at.as_deref().map(normalize_timestamp),
        "cancel_at_period_end": cancel,
        "renewal_mode": row.try_get::<String, _>("renewal_mode").unwrap_or_default(),
        "cancel_effective_at": if cancel { period_end_at.as_deref().map(normalize_timestamp) } else { None },
        "pending_change": pending,
    }))
}

async fn pending_plan_change(
    pool: &AnyPool,
    subscription_id: &str,
) -> Result<Option<Value>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT change.status, plan.code AS plan_code, \
         CAST(change.effective_at AS TEXT) AS effective_text \
         FROM core_subscriptionplanchange change \
         JOIN core_plan plan ON CAST(plan.id AS TEXT) = CAST(change.target_plan_id AS TEXT) \
         WHERE CAST(change.subscription_id AS TEXT) = ? AND change.status = 'scheduled' LIMIT 1",
    )
    .bind(subscription_id)
    .fetch_optional(pool)
    .await?;
    Ok(row.map(|row| {
        json!({
            "plan": row.try_get::<String, _>("plan_code").unwrap_or_default(),
            "effective_at": row
                .try_get::<Option<String>, _>("effective_text")
                .ok()
                .flatten()
                .as_deref()
                .map(normalize_timestamp),
            "status": row.try_get::<String, _>("status").unwrap_or_default(),
        })
    }))
}

fn raw_timestamp(row: &sqlx::any::AnyRow, column: &str) -> Option<String> {
    row.try_get::<Option<String>, _>(column).ok().flatten()
}

async fn set_budget_limits(
    state: &AppState,
    tenant_id: &str,
    daily: i64,
    monthly: i64,
) -> Result<(), Response> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err(unavailable());
    };
    let now_expr = if is_postgres(state) {
        "NOW()"
    } else {
        "datetime('now')"
    };
    let update = format!(
        "UPDATE core_tenanttokenbudget SET daily_limit = ?, monthly_limit = ?, updated_at = {now_expr} \
         WHERE CAST(tenant_id AS TEXT) = ?"
    );
    let updated = sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
        .bind(daily)
        .bind(monthly)
        .bind(tenant_id)
        .execute(pool)
        .await
        .map_err(|error| database_error(error.to_string()))?
        .rows_affected();
    if updated > 0 {
        return Ok(());
    }
    let insert = format!(
        "INSERT INTO core_tenanttokenbudget (id, tenant_id, daily_limit, monthly_limit, created_at, updated_at) \
         VALUES (?, ?, ?, ?, {now_expr}, {now_expr})"
    );
    sqlx::query(sqlx::AssertSqlSafe((insert).to_string()))
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(tenant_id)
        .bind(daily)
        .bind(monthly)
        .execute(pool)
        .await
        .map(|_| ())
        .map_err(|error| database_error(error.to_string()))
}

async fn mark_past_due(pool: &AnyPool, subscription_id: &str, now: &str) -> Result<(), String> {
    sqlx::query(
        "UPDATE core_subscription SET status = 'past_due', updated_at = ? \
         WHERE CAST(id AS TEXT) = ? AND status IN ('active', 'trialing')",
    )
    .bind(now)
    .bind(subscription_id)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|error| error.to_string())
}

async fn open_dunning_attempt(
    _state: &AppState,
    pool: &AnyPool,
    tenant_id: &str,
    subscription_id: &str,
    order_id: Option<&str>,
    reason: &str,
    scheduled_at: chrono::DateTime<chrono::Utc>,
) -> Result<(), String> {
    let attempt_no = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_dunningattempt \
         WHERE CAST(subscription_id AS TEXT) = ?",
    )
    .bind(subscription_id)
    .fetch_one(pool)
    .await
    .unwrap_or(0)
        + 1;
    let now_text = chrono::Utc::now().format("%Y-%m-%d %H:%M:%S").to_string();
    let scheduled_text = scheduled_at.format("%Y-%m-%d %H:%M:%S").to_string();
    sqlx::query(
        "INSERT INTO core_dunningattempt (id, tenant_id, subscription_id, order_id, \
         attempt_no, status, reason, scheduled_at, created_at, updated_at) \
         VALUES (?, ?, ?, ?, ?, 'scheduled', ?, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(tenant_id)
    .bind(subscription_id)
    .bind(order_id)
    .bind(attempt_no)
    .bind(reason)
    .bind(&scheduled_text)
    .bind(&now_text)
    .bind(&now_text)
    .execute(pool)
    .await
    .map(|_| ())
    .map_err(|error| error.to_string())
}

async fn append_billing_audit(
    state: &AppState,
    tenant_id: &str,
    event_type: &str,
    resource_type: &str,
    resource_id: &str,
    actor_id: i64,
    metadata: Value,
) -> Result<(), Response> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err(unavailable());
    };
    let Some(database_url) = state.config.database_url.as_deref() else {
        return Ok(());
    };
    let event = crate::audit::AuditEvent {
        tenant_id: Some(tenant_id),
        project_id: None,
        event_type,
        resource_type,
        resource_id,
        outcome: "success",
        actor_id: Some(actor_id),
        request_id: "",
        remote_addr: None,
        user_agent: "",
        metadata,
    };
    crate::audit::record_event(pool, database_url, event)
        .await
        .map_err(|error| {
            tracing::error!(%error, "rust billing api could not append the subscription audit event");
            unavailable()
        })
}

fn admin_required() -> Response {
    (StatusCode::FORBIDDEN, Json(json!({"error": {"code": "TENANT_ADMIN_REQUIRED", "message": "Tenant owner or admin role is required to change payment credentials.", "details": {}}}))).into_response()
}

fn subscription_error(code: &str, message: &str, http_status: u16, details: Value) -> Response {
    (
        StatusCode::from_u16(http_status).unwrap_or(StatusCode::BAD_REQUEST),
        Json(json!({"error": {"code": code, "message": message, "details": details}})),
    )
        .into_response()
}

async fn ensure_budget(state: &AppState, tenant_id: &str) -> Result<(i64, i64), Response> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err(unavailable());
    };
    let existing = sqlx::query(
        "SELECT daily_limit, monthly_limit FROM core_tenanttokenbudget \
         WHERE CAST(tenant_id AS TEXT) = ? LIMIT 1",
    )
    .bind(tenant_id)
    .fetch_optional(pool)
    .await
    .map_err(|error| database_error(error.to_string()))?;
    if let Some(row) = existing {
        return Ok((
            row.try_get::<i64, _>("daily_limit").unwrap_or(100_000),
            row.try_get::<i64, _>("monthly_limit").unwrap_or(1_000_000),
        ));
    }
    let id = uuid::Uuid::new_v4().to_string();
    let now = if is_postgres(state) {
        "NOW()".to_string()
    } else {
        "datetime('now')".to_string()
    };
    let sql = format!(
        "INSERT INTO core_tenanttokenbudget (id, tenant_id, daily_limit, monthly_limit, created_at, updated_at) \
         VALUES (?, ?, 100000, 1000000, {now}, {now})"
    );
    sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(id)
        .bind(tenant_id)
        .execute(pool)
        .await
        .map_err(|error| database_error(error.to_string()))?;
    Ok((100_000, 1_000_000))
}

async fn period_usage(
    state: &AppState,
    tenant_id: &str,
    start: chrono::DateTime<chrono::Utc>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<i64, Response> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err(unavailable());
    };
    let start_text = format!("{}", start.format("%Y-%m-%d %H:%M:%S"));
    let now_text = format!("{}", now.format("%Y-%m-%d %H:%M:%S"));
    let postgres = is_postgres(state);
    let settled_sql = if postgres {
        "SELECT CAST(SUM(consumed_tokens) AS BIGINT) FROM core_tenanttokenusage \
         WHERE CAST(tenant_id AS TEXT) = ? AND status = 'settled' \
         AND settled_at >= ?::timestamptz AND settled_at <= ?::timestamptz"
    } else {
        "SELECT SUM(consumed_tokens) FROM core_tenanttokenusage \
         WHERE CAST(tenant_id AS TEXT) = ? AND status = 'settled' \
         AND settled_at >= ? AND settled_at <= ?"
    };
    let settled = sqlx::query_scalar::<_, Option<i64>>(settled_sql)
        .bind(tenant_id)
        .bind(&start_text)
        .bind(&now_text)
        .fetch_one(pool)
        .await
        .map_err(|error| database_error(error.to_string()))?
        .unwrap_or(0);
    let reserved_sql = if postgres {
        "SELECT CAST(SUM(reserved_tokens) AS BIGINT) FROM core_tenanttokenusage \
         WHERE CAST(tenant_id AS TEXT) = ? AND status = 'reserved' AND expires_at > ?::timestamptz"
    } else {
        "SELECT SUM(reserved_tokens) FROM core_tenanttokenusage \
         WHERE CAST(tenant_id AS TEXT) = ? AND status = 'reserved' AND expires_at > ?"
    };
    let reserved = sqlx::query_scalar::<_, Option<i64>>(reserved_sql)
        .bind(tenant_id)
        .bind(&now_text)
        .fetch_one(pool)
        .await
        .map_err(|error| database_error(error.to_string()))?
        .unwrap_or(0);
    Ok(settled + reserved)
}

async fn usage_history(state: &AppState, tenant_id: &str) -> Result<Value, Response> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err(unavailable());
    };
    let period_expr = if is_postgres(state) {
        "to_char(settled_at AT TIME ZONE 'UTC', 'YYYY-MM')"
    } else {
        "strftime('%Y-%m', settled_at)"
    };
    let source_expr = "CASE WHEN scope_ref IS NOT NULL AND scope_ref <> '' THEN scope_ref \
         WHEN agent_run_id IS NOT NULL THEN 'agent' ELSE 'workflow' END";
    let sum_expr = if is_postgres(state) {
        "CAST(SUM(consumed_tokens) AS BIGINT)"
    } else {
        "SUM(consumed_tokens)"
    };
    let sql = format!(
        "SELECT {period_expr} AS period, {source_expr} AS source, \
         {sum_expr} AS consumed_tokens FROM core_tenanttokenusage \
         WHERE CAST(tenant_id AS TEXT) = ? AND status = 'settled' AND settled_at IS NOT NULL \
         GROUP BY period, source ORDER BY period DESC, source ASC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(tenant_id)
        .fetch_all(pool)
        .await
        .map_err(|error| database_error(error.to_string()))?;
    Ok(Value::Array(
        rows.iter()
            .map(|row| {
                json!({
                    "period": row.try_get::<String, _>("period").unwrap_or_default(),
                    "source": row.try_get::<String, _>("source").unwrap_or_default(),
                    "consumed_tokens": row.try_get::<i64, _>("consumed_tokens").unwrap_or(0),
                })
            })
            .collect(),
    ))
}

async fn grant_history(state: &AppState, tenant_id: &str) -> Result<Value, Response> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err(unavailable());
    };
    let expires = timestamp(state, "grant", "expires_at");
    let created = timestamp(state, "grant", "created_at");
    let sql = format!(
        "SELECT CAST(grant.id AS TEXT) AS id, CAST(grant.order_id AS TEXT) AS order_id, \
         grant.period, grant.tokens, {expires} AS expires, grant.reason, {created} AS created \
         FROM core_entitlementgrant grant WHERE CAST(grant.tenant_id AS TEXT) = ? \
         ORDER BY grant.created_at DESC"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(tenant_id)
        .fetch_all(pool)
        .await
        .map_err(|error| database_error(error.to_string()))?;
    Ok(Value::Array(
        rows.iter()
            .map(|row| {
                json!({
                    "id": row.try_get::<String, _>("id").unwrap_or_default(),
                    "order": row.try_get::<String, _>("order_id").unwrap_or_default(),
                    "period": row.try_get::<String, _>("period").unwrap_or_default(),
                    "tokens": row.try_get::<i64, _>("tokens").unwrap_or(0),
                    "expires_at": row.try_get::<Option<String>, _>("expires").ok().flatten(),
                    "reason": row.try_get::<String, _>("reason").unwrap_or_default(),
                    "created_at": row.try_get::<String, _>("created").unwrap_or_default(),
                })
            })
            .collect(),
    ))
}

async fn missing_slots(
    state: &AppState,
    channel: &str,
    env_names: &[&str],
    slots: &[&str],
) -> Vec<String> {
    let mut missing = Vec::new();
    for (index, slot) in slots.iter().enumerate() {
        let env_name = env_names.get(index).copied().unwrap_or_default();
        if stored_slot(state, channel, slot).await {
            continue;
        }
        if std::env::var(env_name)
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
        {
            continue;
        }
        missing.push((*slot).to_string());
    }
    missing
}

async fn stored_slot(state: &AppState, channel: &str, slot: &str) -> bool {
    let Some(pool) = state.identity_pool.as_ref() else {
        return false;
    };
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_paymentchannelsecret WHERE channel = ? AND slot = ?",
    )
    .bind(channel)
    .bind(slot)
    .fetch_one(pool)
    .await
    .unwrap_or(0);
    count > 0
}

fn rfc3339(value: chrono::DateTime<chrono::Utc>) -> String {
    value.format("%Y-%m-%dT%H:%M:%S+00:00").to_string()
}

pub(crate) async fn payment_providers(state: &AppState) -> Vec<String> {
    let mut providers = Vec::new();
    if env_slots(
        "alipay",
        &[
            "ALIPAY_APP_ID",
            "ALIPAY_PRIVATE_KEY",
            "ALIPAY_PUBLIC_KEY",
            "ALIPAY_NOTIFY_URL",
        ],
    )
    .await
        || stored_slots(
            state,
            "alipay",
            &["app_id", "private_key", "public_key", "notify_url"],
        )
        .await
    {
        providers.push("alipay".to_string());
    }
    if env_slots(
        "wechat",
        &[
            "WECHATPAY_APPID",
            "WECHATPAY_MCHID",
            "WECHATPAY_API_V3_KEY",
            "WECHATPAY_CERT_SERIAL_NO",
            "WECHATPAY_PRIVATE_KEY",
            "WECHATPAY_PLATFORM_CERT",
            "WECHATPAY_NOTIFY_URL",
        ],
    )
    .await
        || stored_slots(
            state,
            "wechat",
            &[
                "appid",
                "mchid",
                "api_v3_key",
                "serial_no",
                "private_key",
                "platform_cert",
                "notify_url",
            ],
        )
        .await
    {
        providers.push("wechat".to_string());
    }
    providers.sort();
    providers
}

pub(crate) async fn stored_slots(state: &AppState, channel: &str, slots: &[&str]) -> bool {
    let Some(pool) = state.identity_pool.as_ref() else {
        return false;
    };
    for slot in slots {
        let count = sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM core_paymentchannelsecret WHERE channel = ? AND slot = ?",
        )
        .bind(channel)
        .bind(*slot)
        .fetch_one(pool)
        .await
        .unwrap_or(0);
        if count == 0 {
            return false;
        }
    }
    true
}

async fn env_slots(_channel: &str, names: &[&str]) -> bool {
    names.iter().all(|name| {
        std::env::var(name)
            .map(|value| !value.trim().is_empty())
            .unwrap_or(false)
    })
}

pub(crate) async fn tenant_member(
    pool: &AnyPool,
    tenant_id: &str,
    user_id: i64,
) -> Result<bool, String> {
    let count = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_tenantmembership \
         WHERE CAST(tenant_id AS TEXT) = ? AND user_id = ?",
    )
    .bind(tenant_id)
    .bind(user_id)
    .fetch_one(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok(count > 0)
}

fn json_text(state: &AppState, column: &str) -> String {
    if is_postgres(state) {
        format!("CAST({column} AS TEXT)")
    } else {
        column.to_string()
    }
}

fn parse_json(value: Option<String>) -> Option<Value> {
    value.and_then(|value| serde_json::from_str(&value).ok())
}

fn timestamp(state: &AppState, alias: &str, field: &str) -> String {
    if is_postgres(state) {
        format!("to_char({alias}.{field} AT TIME ZONE 'UTC', 'YYYY-MM-DD\"T\"HH24:MI:SS.US\"Z\"')")
    } else {
        format!("strftime('%Y-%m-%dT%H:%M:%fZ', {alias}.{field})")
    }
}

pub(crate) async fn require_user(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<crate::context::SessionUser, Response> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err(unavailable());
    };
    match authenticate(pool, headers).await {
        Ok(user) => Ok(user),
        Err(AuthError::Unauthenticated(message)) => {
            Err((StatusCode::UNAUTHORIZED, Json(json!({"detail": message}))).into_response())
        }
        Err(AuthError::Unavailable(message)) => {
            tracing::error!(%message, "rust billing api could not resolve the session");
            Err(unavailable())
        }
    }
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"detail": "Not found."}))).into_response()
}

fn unavailable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"detail": "The service is temporarily unavailable."})),
    )
        .into_response()
}

fn database_error(error: String) -> Response {
    tracing::error!(%error, "rust billing api database operation failed");
    unavailable()
}

pub async fn renew_subscription(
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
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    if !tenant_admin(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return admin_required();
    }
    let order_id = payload
        .get("order_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if order_id.is_empty() {
        return subscription_error(
            "SUBSCRIPTION_RENEWAL_ORDER_REQUIRED",
            "order_id is required.",
            400,
            json!({}),
        );
    }
    let now = chrono::Utc::now();
    let now_text = now.format("%Y-%m-%d %H:%M:%S").to_string();
    let period_start = timestamp(&state, "subscription", "current_period_start");
    let period_end = timestamp(&state, "subscription", "current_period_end");
    let sql = format!(
        "SELECT CAST(subscription.id AS TEXT) AS id, CAST(subscription.plan_id AS TEXT) AS plan_id, \
         subscription.status, {period_start} AS period_start, {period_end} AS period_end, \
         plan.code AS plan_code, plan.interval, plan.token_quota_daily, plan.token_quota_monthly, \
         CAST(subscription.cancel_at_period_end AS INTEGER) AS cancel_int \
         FROM core_subscription subscription JOIN core_plan plan \
           ON CAST(plan.id AS TEXT) = CAST(subscription.plan_id AS TEXT) \
         WHERE CAST(subscription.tenant_id AS TEXT) = ? \
         ORDER BY subscription.created_at DESC LIMIT 1"
    );
    let subscription = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&tenant_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => {
            return subscription_error(
                "SUBSCRIPTION_NOT_FOUND",
                "No subscription exists for this tenant.",
                404,
                json!({}),
            )
        }
        Err(error) => return database_error(error.to_string()),
    };
    let subscription_id: String = subscription.try_get("id").unwrap_or_default();
    let plan_id: String = subscription.try_get("plan_id").unwrap_or_default();
    let status: String = subscription.try_get("status").unwrap_or_default();
    if status == "cancelled" || status == "expired" {
        return subscription_error(
            "SUBSCRIPTION_INVALID_TRANSITION",
            &format!("Subscription in status {status} cannot be renewed."),
            409,
            json!({"status": status}),
        );
    }
    let order = match sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, CAST(plan_id AS TEXT) AS plan_id, status \
         FROM core_order WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
    )
    .bind(&order_id)
    .bind(&tenant_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error.to_string()),
    };
    let order_plan: String = order.try_get("plan_id").unwrap_or_default();
    let order_status: String = order.try_get("status").unwrap_or_default();
    if order_plan != plan_id {
        return subscription_error(
            "SUBSCRIPTION_RENEWAL_ORDER_MISMATCH",
            "The renewal order does not match the subscription plan.",
            400,
            json!({}),
        );
    }
    if order_status != "paid" {
        return subscription_error(
            "ORDER_STATE_CONFLICT",
            &format!("Order in status {order_status} cannot renew a subscription."),
            409,
            json!({"order_status": order_status}),
        );
    }
    let prior = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_entitlementgrant WHERE CAST(subscription_id AS TEXT) = ? \
         AND expires_at > ?",
    )
    .bind(&subscription_id)
    .bind(&now_text)
    .fetch_one(pool)
    .await
    .unwrap_or(0);
    if prior > 0 {
        return subscription_error(
            "SUBSCRIPTION_GRANT_ALREADY_ISSUED",
            "Quota for the current period was already issued; renew after the period lapses.",
            409,
            json!({}),
        );
    }
    let plan_code: String = subscription.try_get("plan_code").unwrap_or_default();
    let interval: String = subscription.try_get("interval").unwrap_or_default();
    let tokens: i64 = subscription.try_get("token_quota_monthly").unwrap_or(0);
    let daily_tokens: i64 = subscription.try_get("token_quota_daily").unwrap_or(0);
    let existing_end: Option<String> = subscription.try_get("period_end").ok();
    let base = existing_end
        .as_deref()
        .and_then(db_time)
        .filter(|value| *value > now)
        .unwrap_or(now);
    let new_end = base + chrono::Duration::days(if interval == "yearly" { 365 } else { 30 });
    let new_end_text = new_end.format("%Y-%m-%d %H:%M:%S").to_string();
    let grant_id = uuid::Uuid::new_v4().to_string();
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error.to_string()),
    };
    let update = sqlx::query(
        "UPDATE core_subscription SET current_period_start = ?, current_period_end = ?, \
         cancel_at_period_end = ?, status = ?, updated_at = ? WHERE CAST(id AS TEXT) = ?",
    )
    .bind(&now_text)
    .bind(&new_end_text)
    .bind(0_i64)
    .bind("active")
    .bind(&now_text)
    .bind(&subscription_id)
    .execute(&mut *transaction)
    .await;
    if let Err(error) = update {
        let _ = transaction.rollback().await;
        return database_error(error.to_string());
    }
    let insert_grant = sqlx::query(
        "INSERT INTO core_entitlementgrant (id, tenant_id, order_id, subscription_id, \
         period, tokens, expires_at, reason, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&grant_id)
    .bind(&tenant_id)
    .bind(&order_id)
    .bind(&subscription_id)
    .bind("monthly")
    .bind(tokens)
    .bind(&new_end_text)
    .bind(format!("renewal:{plan_code}"))
    .bind(&now_text)
    .execute(&mut *transaction)
    .await;
    if let Err(error) = insert_grant {
        let _ = transaction.rollback().await;
        return database_error(error.to_string());
    }
    let updated = sqlx::query(
        "UPDATE core_tenanttokenbudget SET daily_limit = ?, monthly_limit = ?, updated_at = ? \
         WHERE CAST(tenant_id AS TEXT) = ?",
    )
    .bind(daily_tokens)
    .bind(tokens)
    .bind(&now_text)
    .bind(&tenant_id)
    .execute(&mut *transaction)
    .await;
    match updated {
        Ok(result) if result.rows_affected() == 0 => {
            if let Err(error) = sqlx::query(
                "INSERT INTO core_tenanttokenbudget (id, tenant_id, daily_limit, monthly_limit, \
                 created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?)",
            )
            .bind(uuid::Uuid::new_v4().to_string())
            .bind(&tenant_id)
            .bind(daily_tokens)
            .bind(tokens)
            .bind(&now_text)
            .bind(&now_text)
            .execute(&mut *transaction)
            .await
            {
                let _ = transaction.rollback().await;
                return database_error(error.to_string());
            }
        }
        Ok(_) => {}
        Err(error) => {
            let _ = transaction.rollback().await;
            return database_error(error.to_string());
        }
    }
    let resource_id = subscription_id.clone();
    if let Err(error) = crate::audit::record_event_in_transaction(
        &mut transaction,
        is_postgres(&state),
        &crate::audit::AuditEvent {
            tenant_id: Some(&tenant_id),
            project_id: None,
            event_type: "billing.subscription.renewed",
            resource_type: "subscription",
            resource_id: &resource_id,
            outcome: "success",
            actor_id: Some(user.id),
            request_id: headers
                .get("x-request-id")
                .and_then(|value| value.to_str().ok())
                .unwrap_or(""),
            remote_addr: None,
            user_agent: headers
                .get("user-agent")
                .and_then(|value| value.to_str().ok())
                .unwrap_or(""),
            metadata: json!({
                "order_id": order_id,
                "grant_id": grant_id,
                "plan_code": plan_code,
                "tokens": tokens,
            }),
        },
    )
    .await
    {
        let _ = transaction.rollback().await;
        return database_error(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error.to_string());
    }
    Json(json!({
        "subscription": {
            "id": subscription_id,
            "plan": plan_code,
            "status": "active",
            "started_at": subscription.try_get::<Option<String>, _>("period_start").ok().flatten().map(|value| normalize_timestamp(&value)),
            "current_period_start": normalize_timestamp(&now_text),
            "current_period_end": normalize_timestamp(&new_end_text),
            "cancel_at_period_end": false,
            "renewal_mode": "manual",
            "cancel_effective_at": null,
        },
        "grant": {"id": grant_id, "tokens": tokens},
    }))
    .into_response()
}

fn db_time(value: &str) -> Option<chrono::DateTime<chrono::Utc>> {
    if let Ok(parsed) = chrono::DateTime::parse_from_rfc3339(value) {
        return Some(parsed.with_timezone(&chrono::Utc));
    }
    for format in ["%Y-%m-%d %H:%M:%S%.f", "%Y-%m-%d %H:%M:%S"] {
        if let Ok(parsed) = chrono::NaiveDateTime::parse_from_str(value, format) {
            return Some(chrono::Utc.from_utc_datetime(&parsed));
        }
    }
    None
}

pub async fn create_order(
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
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    match tenant_admin(pool, &tenant_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return admin_required(),
        Err(error) => return database_error(error),
    }
    let plan_code = payload
        .get("plan_code")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let channel = payload
        .get("channel")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let idempotency_key = payload
        .get("idempotency_key")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if !matches!(channel.as_str(), "wechat" | "alipay") {
        return order_error(
            StatusCode::BAD_REQUEST,
            "PAYMENT_CHANNEL_NOT_SUPPORTED",
            &format!("Channel {channel:?} is not supported."),
        );
    }
    if plan_code.is_empty() || idempotency_key.is_empty() {
        return order_error(
            StatusCode::BAD_REQUEST,
            "ORDER_INVALID",
            "plan_code and idempotency_key are required.",
        );
    }
    let true_literal = if is_postgres(&state) { "TRUE" } else { "1" };
    let plan_sql = format!(
        "SELECT CAST(plan.id AS TEXT) AS id, plan.price_cents, plan.currency, plan.region_scope \
         FROM core_plan plan WHERE plan.code = ? AND plan.active = {true_literal} LIMIT 1"
    );
    let plan = match sqlx::query(sqlx::AssertSqlSafe((plan_sql).to_string()))
        .bind(&plan_code)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error.to_string()),
    };
    let region_scope: String = plan.try_get("region_scope").unwrap_or_default();
    if region_scope != "domestic" {
        return order_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "PURCHASE_REGION_NOT_SUPPORTED",
            "The selected plan is not purchasable in this region.",
        );
    }
    match region_gate(pool, &tenant_id, true_literal).await {
        Ok(true) => {}
        Ok(false) => {
            return order_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "PURCHASE_REGION_NOT_SUPPORTED",
                "The selected plan is not purchasable in this region.",
            )
        }
        Err(error) => return database_error(error),
    }
    let existing_sql = order_select(&state, "AND order_row.idempotency_key = ? LIMIT 1");
    let existing = match sqlx::query(sqlx::AssertSqlSafe((existing_sql).to_string()))
        .bind(&tenant_id)
        .bind(&idempotency_key)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => Some(row),
        Ok(None) => None,
        Err(error) => return database_error(error.to_string()),
    };
    if let Some(row) = existing {
        return Json(order_payload(&row)).into_response();
    }
    let fake_enabled = std::env::var("BILLING_FAKE_PROVIDER_ENABLED")
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
        .unwrap_or(false);
    let provider_ready = crate::payments::is_configured(&state, &channel).await;
    let native_channel = provider_ready || (fake_enabled && channel == "wechat");
    if !native_channel {
        return order_error(
            StatusCode::CONFLICT,
            "PAYMENT_PROVIDER_NOT_CONFIGURED",
            "No native payment provider is configured for this channel.",
        );
    }
    let plan_id: String = plan.try_get("id").unwrap_or_default();
    let net_cents: i64 = plan.try_get("price_cents").unwrap_or(0);
    let currency: String = plan
        .try_get("currency")
        .unwrap_or_else(|_| "CNY".to_string());
    // Tax is quoted on the net plan price, so the invoice keeps the pre-tax
    // subtotal and the tax line separate from the total charged.
    let profile = match crate::billing_lifecycle::tax_profile(pool, &tenant_id).await {
        Ok(profile) => profile,
        Err(error) => return database_error(error),
    };
    let (subtotal_cents, tax_cents) =
        crate::billing_lifecycle::tax_breakdown(net_cents, profile.rate_bps);
    let amount_cents = subtotal_cents.saturating_add(tax_cents);
    let tax_label = profile.label.clone();
    let order_id = uuid::Uuid::new_v4().to_string();
    let order_context = crate::payments::OrderContext {
        id: order_id.clone(),
        amount_cents,
        currency: currency.clone(),
        plan_code: plan_code.clone(),
    };
    let (trade_no, instructions) = if provider_ready {
        match crate::payments::create_payment(&state, &channel, &order_context).await {
            Ok(payment) => (payment.trade_no, payment.instructions),
            Err(error) => {
                return order_error(
                    if error.code == "PAYMENT_PROVIDER_NOT_CONFIGURED" {
                        StatusCode::CONFLICT
                    } else {
                        StatusCode::BAD_GATEWAY
                    },
                    error.code,
                    &error.message,
                )
            }
        }
    } else {
        let trade_no = format!("fake-{order_id}");
        (
            trade_no.clone(),
            json!({
                "provider": "fake",
                "trade_no": trade_no,
                "prepay_id": format!("fake-prepay-{order_id}"),
                "code_url": format!("weixin://wxpay/bizpayurl?pr=fake{order_id}"),
            }),
        )
    };
    let now = if is_postgres(&state) {
        "NOW()".to_string()
    } else {
        "datetime('now')".to_string()
    };
    let insert = format!(
        "INSERT INTO core_order (id, tenant_id, plan_id, status, amount_cents, refunded_cents, \
         currency, channel, provider_trade_no, payment_instruction, paid_at, idempotency_key, \
         subtotal_cents, tax_cents, tax_rate_bps, tax_label, \
         invoice_legal_name, invoice_tax_id, invoice_country, \
         created_by_id, created_at, updated_at) VALUES (?, ?, ?, 'pending', ?, 0, ?, ?, ?, ?, \
         NULL, ?, ?, ?, ?, ?, ?, ?, ?, ?, {now}, {now})"
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((insert).to_string()))
        .bind(&order_id)
        .bind(&tenant_id)
        .bind(&plan_id)
        .bind(amount_cents)
        .bind(&currency)
        .bind(&channel)
        .bind(&trade_no)
        .bind(serde_json::to_string(&instructions).unwrap_or_else(|_| "{}".to_string()))
        .bind(&idempotency_key)
        .bind(subtotal_cents)
        .bind(tax_cents)
        .bind(profile.rate_bps)
        .bind(&tax_label)
        .bind(&profile.legal_name)
        .bind(&profile.tax_id)
        .bind(&profile.country)
        .bind(user.id)
        .execute(pool)
        .await
    {
        return database_error(error.to_string());
    }
    let _ = crate::audit::record_event(
        pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: Some(&tenant_id),
            project_id: None,
            event_type: "billing.order.created",
            resource_type: "order",
            resource_id: &order_id,
            outcome: "success",
            actor_id: Some(user.id),
            request_id: "",
            remote_addr: None,
            user_agent: "",
            metadata: json!({"channel": channel, "plan_code": plan_code}),
        },
    )
    .await;
    let sql = order_select(&state, "AND CAST(order_row.id AS TEXT) = ? LIMIT 1");
    match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&tenant_id)
        .bind(&order_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => {
            let mut payload = order_payload(&row);
            payload["payment"] = instructions;
            (StatusCode::CREATED, Json(payload)).into_response()
        }
        Ok(None) => not_found(),
        Err(error) => database_error(error.to_string()),
    }
}

async fn region_gate(pool: &AnyPool, tenant_id: &str, true_literal: &str) -> Result<bool, String> {
    let sql = format!(
        "SELECT COUNT(*) FROM core_modelprovider provider WHERE CAST(provider.tenant_id AS TEXT) = ? \
         AND provider.enabled = {true_literal} AND TRIM(COALESCE(provider.deployment_region, '')) <> 'domestic'"
    );
    let count = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(tenant_id)
        .fetch_one(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(count == 0)
}

fn order_error(status_code: StatusCode, code: &str, message: &str) -> Response {
    (
        status_code,
        Json(json!({"error": {"code": code, "message": message, "details": {}}})),
    )
        .into_response()
}

/// Apply a provider-confirmed payment exactly once.
///
/// Callbacks are the fast path, but a lost callback must not strand a paid
/// order forever. Status polling and the expiry sweeper call this same routine;
/// the row lock, status check and unique grant make every path idempotent.
pub async fn record_paid_order(
    state: &AppState,
    tenant_id: &str,
    order_id: &str,
    channel: &str,
) -> Result<bool, String> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err("Identity pool is not configured.".to_string());
    };
    let row = sqlx::query(
        "SELECT order_row.status, order_row.amount_cents, plan.token_quota_monthly, \
         plan.token_quota_daily FROM core_order order_row \
         JOIN core_plan plan ON CAST(plan.id AS TEXT) = CAST(order_row.plan_id AS TEXT) \
         WHERE CAST(order_row.id AS TEXT) = ? AND CAST(order_row.tenant_id AS TEXT) = ? \
           AND order_row.channel = ? LIMIT 1",
    )
    .bind(order_id)
    .bind(tenant_id)
    .bind(channel)
    .fetch_optional(pool)
    .await
    .map_err(|error| error.to_string())?;
    let Some(row) = row else {
        return Ok(false);
    };
    let status: String = row.try_get("status").unwrap_or_default();
    if status == "paid" {
        return Ok(false);
    }
    if !matches!(status.as_str(), "created" | "pending") {
        return Ok(false);
    }
    let amount: i64 = row.try_get("amount_cents").unwrap_or(0);
    let tokens: i64 = row.try_get("token_quota_monthly").unwrap_or(0);
    let daily: i64 = row.try_get("token_quota_daily").unwrap_or(0);
    let postgres = is_postgres(state);
    let now = if postgres { "NOW()" } else { "datetime('now')" };
    let mut transaction = pool.begin().await.map_err(|error| error.to_string())?;
    let update = format!(
        "UPDATE core_order SET status = 'paid', paid_at = COALESCE(paid_at, {now}), \
         updated_at = {now} WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ? \
         AND status IN ('created', 'pending')"
    );
    let affected = sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
        .bind(order_id)
        .bind(tenant_id)
        .execute(&mut *transaction)
        .await
        .map_err(|error| error.to_string())?
        .rows_affected();
    if affected == 0 {
        let _ = transaction.rollback().await;
        return Ok(false);
    }
    let existing: i64 = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM core_entitlementgrant WHERE CAST(order_id AS TEXT) = ?",
    )
    .bind(order_id)
    .fetch_one(&mut *transaction)
    .await
    .map_err(|error| error.to_string())?;
    if existing == 0 {
        let grant_id = uuid::Uuid::new_v4().simple().to_string();
        let expires = if postgres {
            "NOW() + INTERVAL '30 days'".to_string()
        } else {
            "datetime('now', '+30 days')".to_string()
        };
        let insert_grant = format!(
            "INSERT INTO core_entitlementgrant (id, tenant_id, order_id, subscription_id, \
             period, tokens, expires_at, reason, created_at) \
             VALUES (?, ?, ?, NULL, 'monthly', ?, {expires}, ?, {now})"
        );
        sqlx::query(sqlx::AssertSqlSafe((insert_grant).to_string()))
            .bind(&grant_id)
            .bind(tenant_id)
            .bind(order_id)
            .bind(tokens)
            .bind(format!("order:{order_id}"))
            .execute(&mut *transaction)
            .await
            .map_err(|error| error.to_string())?;
        crate::token_budget::ensure_budget_row(&mut transaction, postgres, tenant_id)
            .await
            .map_err(|error| error.to_string())?;
        let budget = format!(
            "UPDATE core_tenanttokenbudget SET monthly_limit = monthly_limit + ?, \
             daily_limit = CASE WHEN daily_limit < ? THEN ? ELSE daily_limit END, \
             updated_at = {now} WHERE CAST(tenant_id AS TEXT) = ?"
        );
        sqlx::query(sqlx::AssertSqlSafe((budget).to_string()))
            .bind(tokens)
            .bind(daily)
            .bind(daily)
            .bind(tenant_id)
            .execute(&mut *transaction)
            .await
            .map_err(|error| error.to_string())?;
    }
    transaction
        .commit()
        .await
        .map_err(|error| error.to_string())?;
    recover_past_due_subscription(pool, tenant_id, order_id, postgres).await;
    let _ = crate::audit::record_event(
        pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: Some(tenant_id),
            project_id: None,
            event_type: "billing.order.reconciled",
            resource_type: "order",
            resource_id: order_id,
            outcome: "success",
            actor_id: None,
            request_id: "",
            remote_addr: None,
            user_agent: "order-reconciliation",
            metadata: json!({"channel": channel, "amount_cents": amount}),
        },
    )
    .await;
    Ok(true)
}

pub async fn get_order_status(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, order_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    let sql = order_select(&state, "AND CAST(order_row.id AS TEXT) = ? LIMIT 1");
    let row = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&tenant_id)
        .bind(&order_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error.to_string()),
    };
    let mut status: String = row.try_get("status").unwrap_or_default();
    let mut payload = order_payload(&row);
    let payment_text: Option<String> = row.try_get("payment_text").ok();
    if let Some(payment) = payment_text.and_then(|text| serde_json::from_str::<Value>(&text).ok()) {
        payload["payment"] = payment;
    }
    let channel: String = row.try_get("channel").unwrap_or_default();
    let amount_cents: i64 = row.try_get("amount_cents").unwrap_or(0);
    let currency: String = row
        .try_get("currency")
        .unwrap_or_else(|_| "CNY".to_string());
    let plan_code: String = row.try_get("plan_code").unwrap_or_default();
    let mut provider_status = if status == "pending" {
        "unknown".to_string()
    } else {
        String::new()
    };
    let mut provider_error = String::new();
    if status == "pending" && crate::payments::is_configured(&state, &channel).await {
        let context = crate::payments::OrderContext {
            id: order_id.clone(),
            amount_cents,
            currency,
            plan_code,
        };
        match crate::payments::query_order(&state, &channel, &context).await {
            Ok(provider_state) => {
                provider_status = provider_state.status.clone();
                if provider_status == "paid" {
                    if let Some(provider_amount) = provider_state.amount_cents {
                        if provider_amount != amount_cents {
                            provider_status = "amount_mismatch".to_string();
                            provider_error = "PAYMENT_AMOUNT_MISMATCH".to_string();
                        }
                    }
                    if provider_status == "paid"
                        && record_paid_order(&state, &tenant_id, &order_id, &channel)
                            .await
                            .unwrap_or(false)
                    {
                        status = "paid".to_string();
                        payload["status"] = Value::String(status.clone());
                    }
                }
            }
            Err(error) => {
                provider_status = "unknown".to_string();
                provider_error = error.code.to_string();
            }
        }
    }
    payload["provider_status"] = Value::String(provider_status);
    payload["provider_error"] = Value::String(provider_error);
    Json(payload).into_response()
}

pub async fn close_order(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, order_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    if !tenant_member(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return not_found();
    }
    match tenant_admin(pool, &tenant_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return admin_required(),
        Err(error) => return database_error(error),
    }
    let sql = order_select(&state, "AND CAST(order_row.id AS TEXT) = ? LIMIT 1");
    let row = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&tenant_id)
        .bind(&order_id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error.to_string()),
    };
    let status: String = row.try_get("status").unwrap_or_default();
    let channel: String = row.try_get("channel").unwrap_or_default();
    if !matches!(status.as_str(), "created" | "pending") {
        return order_error(
            StatusCode::CONFLICT,
            "ORDER_STATE_CONFLICT",
            &format!("Order in status {status} cannot be closed."),
        );
    }
    let fake = std::env::var("BILLING_FAKE_PROVIDER_ENABLED")
        .map(|value| {
            matches!(
                value.trim().to_ascii_lowercase().as_str(),
                "1" | "true" | "yes"
            )
        })
        .unwrap_or(false);
    let provider_ready = crate::payments::is_configured(&state, &channel).await;
    if status == "pending" {
        if provider_ready {
            let context = crate::payments::OrderContext {
                id: order_id.clone(),
                amount_cents: row.try_get("amount_cents").unwrap_or(0),
                currency: row
                    .try_get("currency")
                    .unwrap_or_else(|_| "CNY".to_string()),
                plan_code: row.try_get("plan_code").unwrap_or_default(),
            };
            match crate::payments::query_order(&state, &channel, &context).await {
                Ok(provider_state) if provider_state.status == "paid" => {
                    let _ = crate::audit::record_event(
                        pool,
                        state.config.database_url.as_deref().unwrap_or(""),
                        crate::audit::AuditEvent {
                            tenant_id: Some(&tenant_id),
                            project_id: None,
                            event_type: "billing.order.close_refused_paid",
                            resource_type: "order",
                            resource_id: &order_id,
                            outcome: "denied",
                            actor_id: Some(user.id),
                            request_id: "",
                            remote_addr: None,
                            user_agent: "",
                            metadata: json!({"channel": channel}),
                        },
                    )
                    .await;
                    return order_error(
                        StatusCode::CONFLICT,
                        "ORDER_ALREADY_PAID",
                        "The provider reports this order as paid; refund it instead of closing.",
                    );
                }
                Ok(_) => {}
                Err(error) => {
                    return order_error(
                        StatusCode::BAD_GATEWAY,
                        "PAYMENT_QUERY_FAILED",
                        &error.message,
                    )
                }
            }
            if let Err(error) = crate::payments::close_payment(&state, &channel, &context).await {
                let _ = crate::audit::record_event(
                    pool,
                    state.config.database_url.as_deref().unwrap_or(""),
                    crate::audit::AuditEvent {
                        tenant_id: Some(&tenant_id),
                        project_id: None,
                        event_type: "billing.order.close_failed",
                        resource_type: "order",
                        resource_id: &order_id,
                        outcome: "failure",
                        actor_id: Some(user.id),
                        request_id: "",
                        remote_addr: None,
                        user_agent: "",
                        metadata: json!({"channel": channel, "code": error.code}),
                    },
                )
                .await;
                return order_error(StatusCode::BAD_GATEWAY, error.code, &error.message);
            }
        } else if !(fake && channel == "wechat") {
            return order_error(
                StatusCode::CONFLICT,
                "PAYMENT_PROVIDER_NOT_CONFIGURED",
                "No native payment provider is configured for this channel.",
            );
        }
    }
    let now = if is_postgres(&state) {
        "NOW()".to_string()
    } else {
        "datetime('now')".to_string()
    };
    let update = format!(
        "UPDATE core_order SET status = 'closed', updated_at = {now} \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?"
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
        .bind(&order_id)
        .bind(&tenant_id)
        .execute(pool)
        .await
    {
        return database_error(error.to_string());
    }
    let _ = crate::audit::record_event(
        pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: Some(&tenant_id),
            project_id: None,
            event_type: "billing.order.closed",
            resource_type: "order",
            resource_id: &order_id,
            outcome: "success",
            actor_id: Some(user.id),
            request_id: "",
            remote_addr: None,
            user_agent: "",
            metadata: json!({"channel": channel}),
        },
    )
    .await;
    get_order(State(state), headers, Path((tenant_id, order_id))).await
}

pub(crate) fn unavailable_response() -> Response {
    unavailable()
}

pub(crate) fn not_found_response() -> Response {
    not_found()
}

pub(crate) fn admin_required_response() -> Response {
    admin_required()
}

pub(crate) fn database_error_response(error: String) -> Response {
    database_error(error)
}

pub(crate) async fn append_billing_audit_public(
    state: &AppState,
    tenant_id: &str,
    event_type: &str,
    resource_type: &str,
    resource_id: &str,
    actor_id: i64,
    metadata: Value,
) -> Result<(), Response> {
    append_billing_audit(
        state,
        tenant_id,
        event_type,
        resource_type,
        resource_id,
        actor_id,
        metadata,
    )
    .await
}

#[cfg(test)]
mod seller_identity_tests {
    use super::*;
    use std::collections::HashMap;

    #[test]
    fn seller_identity_reads_deployment_configuration() {
        let vars = HashMap::from([
            ("BILLING_SELLER_LEGAL_NAME", "  Acme Cloud Ltd  "),
            ("BILLING_SELLER_TAX_ID", " EU123 "),
            ("BILLING_SELLER_COUNTRY", " de "),
        ]);
        let seller = seller_identity_from(|key| vars.get(key).map(|value| (*value).to_string()));
        assert_eq!(seller["legal_name"], "Acme Cloud Ltd");
        assert_eq!(seller["tax_id"], "EU123");
        assert_eq!(seller["country"], "DE");
    }

    #[test]
    fn unset_seller_identity_is_not_invented() {
        let seller = seller_identity_from(|_| None);
        assert_eq!(seller["legal_name"], "");
        assert_eq!(seller["tax_id"], "");
        assert_eq!(seller["country"], "");
    }
}

#[cfg(test)]
mod invoice_html_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn html_escapes_buyer_text_and_renders_money() {
        let order = json!({
            "plan": "starter<script>",
            "currency": "CNY",
            "subtotal_cents": 10000,
            "tax_cents": 600,
            "amount_cents": 10600,
            "refunded_cents": 0,
            "tax_label": "VAT 6%",
            "paid_at": "2026-12-05T00:00:00Z",
            "invoice": {
                "legal_name": "A & B <Ltd>",
                "tax_id": "91310000",
                "country": "CN"
            }
        });
        let seller = json!({"legal_name": "Acme & Co", "tax_id": "EU1", "country": "DE"});
        let html = render_invoice_html("order-1", &order, &seller);
        assert!(html.contains("A &amp; B &lt;Ltd&gt;"));
        assert!(html.contains("starter&lt;script&gt;"));
        assert!(html.contains("Acme &amp; Co"));
        assert!(html.contains("106.00"));
        assert!(html.contains("6.00"));
        assert!(!html.contains("<script>"));
    }

    #[test]
    fn money_never_loses_cents() {
        assert_eq!(money(0), "0.00");
        assert_eq!(money(5), "0.05");
        assert_eq!(money(10600), "106.00");
    }
}
