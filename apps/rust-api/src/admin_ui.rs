//! Native staff console replacing the retired Django admin.
//!
//! The console is table-driven: it reads the live schema, exposes only
//! non-secret tables, and renders list/detail/edit pages with staff-only
//! authentication. Every value is escaped before it reaches HTML.

use std::collections::BTreeMap;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{Html, IntoResponse, Redirect, Response};
use serde_json::{json, Value};
use sqlx::any::AnyRow;
use sqlx::Row;

use crate::proxy::AppState;

const PAGE_SIZE: i64 = 25;

#[derive(Clone)]
struct Column {
    name: String,
    data_type: String,
    primary: bool,
}

fn escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

fn title_case(value: &str) -> String {
    value
        .split('_')
        .map(|part| {
            let mut chars = part.chars();
            match chars.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn is_postgres(state: &AppState) -> bool {
    state
        .config
        .database_url
        .as_deref()
        .is_some_and(|url| url.starts_with("postgres"))
}

fn safe_identifier(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '_')
        && !value.starts_with("sqlite_")
}

fn sensitive_table(name: &str) -> bool {
    matches!(
        name,
        "rust_sessions"
            | "platform_credentials"
            | "core_agentplugincredential"
            | "core_paymentchannelsecret"
            | "core_providercredential"
    ) || name.contains("secret")
        || name.contains("credential")
}

fn sensitive_column(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("secret")
        || lower.contains("password")
        || lower.contains("token_hash")
        || lower.contains("private_key")
        || lower.ends_with("_hash")
        || lower == "credential_ref"
        || lower.contains("sealed")
}

fn cast_placeholder(column: &Column, index: usize) -> String {
    let kind = column.data_type.to_ascii_lowercase();
    if kind.contains("int") {
        return format!("CAST(${index} AS BIGINT)");
    }
    if kind.contains("bool") {
        return format!("CAST(${index} AS BOOLEAN)");
    }
    if kind.contains("numeric") || kind.contains("decimal") {
        return format!("CAST(${index} AS NUMERIC)");
    }
    if kind.contains("double") || kind.contains("float") || kind.contains("real") {
        return format!("CAST(${index} AS DOUBLE PRECISION)");
    }
    format!("${index}")
}

async fn table_names(state: &AppState, pool: &sqlx::AnyPool) -> Result<Vec<String>, String> {
    let rows = if is_postgres(state) {
        sqlx::query("SELECT CAST(table_name AS TEXT) AS name FROM information_schema.tables WHERE table_schema = current_schema() AND table_type = 'BASE TABLE'")
            .fetch_all(pool)
            .await
    } else {
        sqlx::query("SELECT name FROM sqlite_master WHERE type = 'table'")
            .fetch_all(pool)
            .await
    }
    .map_err(|error| error.to_string())?;
    Ok(rows
        .iter()
        .filter_map(|row| row.try_get::<String, _>("name").ok())
        .filter(|name| safe_identifier(name) && !sensitive_table(name))
        .filter(|name| name.starts_with("core_") || name.starts_with("platform_"))
        .collect())
}

async fn columns(
    state: &AppState,
    pool: &sqlx::AnyPool,
    table: &str,
) -> Result<Vec<Column>, String> {
    if !safe_identifier(table) {
        return Err("invalid table".into());
    }
    if is_postgres(state) {
        let rows = sqlx::query(
            "SELECT CAST(column_name AS TEXT) AS name, CAST(data_type AS TEXT) AS data_type \
             FROM information_schema.columns WHERE table_schema = current_schema() \
             AND CAST(table_name AS TEXT) = ? ORDER BY ordinal_position",
        )
        .bind(table)
        .fetch_all(pool)
        .await
        .map_err(|error| error.to_string())?;
        let mut columns = rows
            .iter()
            .filter_map(|row| {
                Some(Column {
                    name: row.try_get("name").ok()?,
                    data_type: row.try_get::<String, _>("data_type").ok()?,
                    primary: false,
                })
            })
            .collect::<Vec<_>>();
        if let Some(primary) = columns.iter_mut().find(|column| column.name == "id") {
            primary.primary = true;
        } else if let Some(first) = columns.first_mut() {
            first.primary = true;
        }
        return Ok(columns);
    }
    let pragma = format!("PRAGMA table_info(\"{table}\")");
    let rows = sqlx::query(sqlx::AssertSqlSafe((pragma).to_string()))
        .fetch_all(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            Some(Column {
                name: row.try_get("name").ok()?,
                data_type: row.try_get::<String, _>("type").unwrap_or_default(),
                primary: row.try_get::<i64, _>("pk").unwrap_or(0) != 0,
            })
        })
        .collect())
}

fn page_shell(title: &str, body: &str) -> String {
    format!(
        r#"<!doctype html><html lang="zh-CN"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<script src="/admin/admin.js" defer></script>
<title>{title} · Platform Admin</title>
<style>
body{{margin:0;font:14px/1.5 -apple-system,BlinkMacSystemFont,"Segoe UI",sans-serif;background:#f5f6f8;color:#1c2330}}
header{{background:#152238;color:#fff;padding:14px 24px;display:flex;gap:18px;align-items:center}}
header a{{color:#dbe6ff;text-decoration:none}} header a:hover{{color:#fff}}
main{{max-width:1180px;margin:24px auto;padding:0 16px}}
.card{{background:#fff;border:1px solid #dde3ec;border-radius:10px;padding:18px;margin-bottom:18px}}
table{{width:100%;border-collapse:collapse;background:#fff}}
th,td{{border-bottom:1px solid #e5eaf2;padding:8px 10px;text-align:left;vertical-align:top;word-break:break-all}}
th{{background:#f8fafc;font-weight:600}} tr:hover td{{background:#fbfdff}}
form.inline{{display:inline}} button{{border:1px solid #cfd8e5;background:#fff;border-radius:6px;padding:6px 10px;cursor:pointer}}
button.primary{{background:#2563eb;color:#fff;border-color:#2563eb}} button.danger{{color:#b42318;border-color:#e5b9b4}}
input,textarea{{width:100%;box-sizing:border-box;padding:7px 9px;border:1px solid #cfd8e5;border-radius:6px}}
label{{display:block;font-weight:600;margin-bottom:4px}} .row{{margin-bottom:14px}}
.muted{{color:#61708a}} .pill{{background:#eef3ff;color:#244a9a;border-radius:999px;padding:2px 8px;font-size:12px}}
nav.crumbs{{margin-bottom:12px}} nav.crumbs a{{color:#2563eb;text-decoration:none}}
.error{{background:#fff1f0;border:1px solid #f3c2bd;color:#8a1f16;padding:10px;border-radius:8px;margin-bottom:12px}}
</style></head><body>
<header><strong>Platform Admin</strong><a href="/admin/">Models</a><a href="/">Console</a></header>
<main>{body}</main></body></html>"#,
        title = escape(title),
        body = body
    )
}

fn not_found() -> Response {
    (
        StatusCode::NOT_FOUND,
        Html(page_shell(
            "Not found",
            "<div class=\"card\">This table is not exposed.</div>",
        )),
    )
        .into_response()
}

fn unavailable(message: &str) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Html(page_shell(
            "Unavailable",
            &format!("<div class=\"card\">{}</div>", escape(message)),
        )),
    )
        .into_response()
}

#[allow(clippy::result_large_err)]
async fn staff(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<crate::context::SessionUser, Response> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err(unavailable("Identity pool is not configured."));
    };
    match crate::context::authenticate(pool, headers).await {
        Ok(user) if user.is_staff => Ok(user),
        Ok(_) => Err((
            StatusCode::FORBIDDEN,
            Html(page_shell(
                "Forbidden",
                "<div class=\"card\">Django admin equivalents require a staff account.</div>",
            )),
        )
            .into_response()),
        Err(crate::context::AuthError::Unauthenticated(_)) => {
            Err(Redirect::to("/login").into_response())
        }
        Err(crate::context::AuthError::Unavailable(message)) => Err(unavailable(&message)),
    }
}

/// Enforce a per-table grant in addition to the staff flag.
#[allow(clippy::result_large_err)]
async fn authorize(
    state: &AppState,
    pool: &sqlx::AnyPool,
    user: &crate::context::SessionUser,
    table: &str,
    action: crate::admin_permissions::Action,
) -> Result<(), Response> {
    let grants = match crate::admin_permissions::grants(pool, user.id).await {
        Ok(grants) => grants,
        Err(error) => {
            return Err(unavailable(&format!(
                "Permission store unavailable: {error}"
            )));
        }
    };
    let _ = state;
    if crate::admin_permissions::allows(&grants, table, action) {
        return Ok(());
    }
    Err((
        StatusCode::FORBIDDEN,
        Html(page_shell(
            "Forbidden",
            &format!(
                "<div class=\"card\">This staff account has no {} permission on <code>{}</code>.</div>",
                crate::admin_permissions::describe(action),
                escape(table)
            ),
        )),
    )
        .into_response())
}

pub async fn permissions_page(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match staff(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable("Identity pool is not configured.");
    };
    let grants = match crate::admin_permissions::grants(pool, user.id).await {
        Ok(grants) => grants,
        Err(error) => return unavailable(&format!("Permission store unavailable: {error}")),
    };
    if !crate::admin_permissions::can_manage(&grants) {
        return (
            StatusCode::FORBIDDEN,
            Html(page_shell(
                "Forbidden",
                "<div class=\"card\">Only an unrestricted staff account may manage permissions.</div>",
            )),
        )
            .into_response();
    }
    let staff_users = sqlx::query_as::<_, (i64, String)>(
        "SELECT id, username FROM platform_users WHERE is_staff = TRUE AND is_active = TRUE ORDER BY username",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let tables = table_names(&state, pool).await.unwrap_or_default();
    let all_grants = sqlx::query_as::<_, (i64, String, i64, i64, i64)>(
        "SELECT user_id, table_name, can_view, can_change, can_delete FROM rust_admin_grant ORDER BY user_id, table_name",
    )
    .fetch_all(pool)
    .await
    .unwrap_or_default();
    let mut body = String::from("<h2>Staff permissions</h2><div class=\"card\"><p class=\"muted\">A staff account with no rows has no admin-table access. Saving rows grants explicit permissions; use <code>*</code> to grant every table.</p><form method=\"post\" action=\"/admin/permissions/\"><div class=\"row\"><label>Staff username</label><select name=\"username\">");
    for (_, username) in &staff_users {
        body.push_str(&format!(
            "<option value=\"{}\"{}>",
            escape(username),
            if username == &user.username {
                " selected"
            } else {
                ""
            }
        ));
        body.push_str(&escape(username));
        body.push_str("</option>");
    }
    body.push_str("</select></div><div class=\"row\"><label>Table</label><select name=\"table\"><option value=\"*\">* (all tables)</option>");
    for table in &tables {
        body.push_str(&format!(
            "<option value=\"{}\">{}</option>",
            escape(table),
            escape(table)
        ));
    }
    body.push_str("</select></div><div class=\"row\"><label><input type=\"checkbox\" name=\"view\" value=\"1\" checked> View</label><label><input type=\"checkbox\" name=\"change\" value=\"1\"> Change</label><label><input type=\"checkbox\" name=\"delete\" value=\"1\"> Delete</label></div><p class=\"muted\">Saving with every box unchecked removes the row.</p><button class=\"primary\" type=\"submit\">Save permission</button>");
    if let Some(token) = crate::auth::csrf_token(&headers) {
        body.push_str(&format!(
            "<input type=\"hidden\" name=\"csrfmiddlewaretoken\" value=\"{}\">",
            escape(&token)
        ));
    }
    body.push_str("</form></div><h2>Explicit grants</h2><div class=\"card\"><table><tr><th>User</th><th>Table</th><th>View</th><th>Change</th><th>Delete</th></tr>");
    let names: std::collections::BTreeMap<i64, &str> = staff_users
        .iter()
        .map(|(id, username)| (*id, username.as_str()))
        .collect();
    for (user_id, table, view, change, delete) in all_grants {
        body.push_str(&format!(
            "<tr><td>{}</td><td><code>{}</code></td><td>{}</td><td>{}</td><td>{}</td></tr>",
            escape(names.get(&user_id).copied().unwrap_or("unknown")),
            escape(&table),
            view != 0,
            change != 0,
            delete != 0
        ));
    }
    body.push_str("</table></div>");
    Html(page_shell("Permissions", &body)).into_response()
}

pub async fn update_permission(
    State(state): State<AppState>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Response {
    let user = match staff(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable("Identity pool is not configured.");
    };
    let grants = match crate::admin_permissions::grants(pool, user.id).await {
        Ok(grants) => grants,
        Err(error) => return unavailable(&format!("Permission store unavailable: {error}")),
    };
    if !crate::admin_permissions::can_manage(&grants) {
        return (
            StatusCode::FORBIDDEN,
            Html(page_shell(
                "Forbidden",
                "<div class=\"card\">Only an unrestricted staff account may manage permissions.</div>",
            )),
        )
            .into_response();
    }
    let form: Vec<(String, String)> = url::form_urlencoded::parse(&body).into_owned().collect();
    let token = form
        .iter()
        .find(|(name, _)| name == "csrfmiddlewaretoken")
        .map(|(_, value)| value.as_str())
        .unwrap_or("");
    if let Err(response) = crate::auth::enforce_csrf_token(&headers, token) {
        return *response;
    }
    let field = |name: &str| {
        form.iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .unwrap_or("")
    };
    let username = field("username");
    let table = field("table");
    if username.is_empty() || table.is_empty() {
        return not_found();
    }
    let target = sqlx::query_scalar::<_, i64>(
        "SELECT id FROM platform_users WHERE username = ? AND is_staff = TRUE LIMIT 1",
    )
    .bind(username)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten();
    let Some(target) = target else {
        return not_found();
    };
    let view = !field("view").is_empty();
    let change = !field("change").is_empty();
    let delete = !field("delete").is_empty();
    if let Err(error) =
        crate::admin_permissions::replace(pool, target, table, view, change, delete).await
    {
        return unavailable(&error.to_string());
    }
    record_admin_audit(
        &state,
        pool,
        user.id,
        "rust_admin_grant",
        &format!("{target}:{table}"),
        "permission_update",
        json!({"view": view, "change": change, "delete": delete, "target": target}),
    )
    .await;
    Redirect::to("/admin/permissions/").into_response()
}

pub async fn dashboard(State(state): State<AppState>, headers: HeaderMap) -> Response {
    let user = match staff(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable("Identity pool is not configured.");
    };
    let tables = match table_names(&state, pool).await {
        Ok(tables) => tables,
        Err(error) => return unavailable(&error),
    };
    let grants = match crate::admin_permissions::grants(pool, user.id).await {
        Ok(grants) => grants,
        Err(error) => return unavailable(&format!("Permission store unavailable: {error}")),
    };
    let manageable = crate::admin_permissions::can_manage(&grants);
    let mut body = String::from("<h2>Registered tables</h2>");
    if manageable {
        body.push_str("<p><a href=\"/admin/permissions/\">Manage staff permissions</a></p>");
    }
    body.push_str("<div class=\"card\"><table><tr><th>Table</th><th>Label</th><th></th></tr>");
    for table in tables {
        if !crate::admin_permissions::allows(
            &grants,
            &table,
            crate::admin_permissions::Action::View,
        ) {
            continue;
        }
        body.push_str(&format!(
            "<tr><td><code>{}</code></td><td>{}</td><td><a href=\"/admin/{}/\">browse</a></td></tr>",
            escape(&table),
            escape(&title_case(table.trim_start_matches("core_"))),
            table
        ));
    }
    body.push_str("</table></div>");
    Html(page_shell("Dashboard", &body)).into_response()
}

pub async fn list_rows(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(table): Path<String>,
    Query(params): Query<BTreeMap<String, String>>,
) -> Response {
    let user = match staff(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    if sensitive_table(&table) {
        return not_found();
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable("Identity pool is not configured.");
    };
    if let Err(response) = authorize(
        &state,
        pool,
        &user,
        &table,
        crate::admin_permissions::Action::View,
    )
    .await
    {
        return response;
    }
    let columns = match columns(&state, pool, &table).await {
        Ok(columns) => columns,
        Err(error) => return unavailable(&error),
    };
    if columns.is_empty() {
        return unavailable("Unknown table.");
    }
    let search = params
        .get("q")
        .map(|value| value.trim().to_string())
        .unwrap_or_default();
    let page = params
        .get("page")
        .and_then(|value| value.parse::<i64>().ok())
        .unwrap_or(1)
        .max(1);
    let searchable: Vec<&Column> = columns
        .iter()
        .filter(|column| !sensitive_column(&column.name))
        .filter(|column| {
            let kind = column.data_type.to_ascii_lowercase();
            kind.contains("char") || kind.contains("text") || kind.contains("uuid")
        })
        .take(8)
        .collect();
    let mut where_sql = String::new();
    if !search.is_empty() && !searchable.is_empty() {
        let clauses = searchable
            .iter()
            .map(|column| format!("CAST({} AS TEXT) LIKE ?", column.name))
            .collect::<Vec<_>>()
            .join(" OR ");
        where_sql = format!(" WHERE ({clauses})");
    }
    let count_sql = format!("SELECT COUNT(*) FROM {table}{where_sql}");
    let mut count_query =
        sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe((count_sql).to_string()));
    if !search.is_empty() && !searchable.is_empty() {
        for _ in searchable.iter() {
            count_query = count_query.bind(format!("%{search}%"));
        }
    }
    let total = count_query.fetch_one(pool).await.unwrap_or(0);
    let pages = ((total + PAGE_SIZE - 1) / PAGE_SIZE).max(1);
    let select_sql = format!(
        "SELECT * FROM {table}{where_sql} ORDER BY 1 DESC LIMIT {PAGE_SIZE} OFFSET {}",
        (page - 1) * PAGE_SIZE
    );
    let mut select_query = sqlx::query(sqlx::AssertSqlSafe((select_sql).to_string()));
    if !search.is_empty() && !searchable.is_empty() {
        for _ in searchable.iter() {
            select_query = select_query.bind(format!("%{search}%"));
        }
    }
    let rows: Vec<AnyRow> = match select_query.fetch_all(pool).await {
        Ok(rows) => rows,
        Err(error) => return unavailable(&error.to_string()),
    };
    let primary = columns
        .iter()
        .find(|column| column.primary)
        .map(|column| column.name.clone())
        .unwrap_or_else(|| columns[0].name.clone());
    let mut body = format!(
        "<nav class=\"crumbs\"><a href=\"/admin/\">Models</a> / {}</nav><h2>{}</h2>",
        escape(&table),
        escape(&title_case(table.trim_start_matches("core_")))
    );
    body.push_str(&format!(
        "<form class=\"card\" method=\"get\" action=\"/admin/{}/\"><label>Search</label><input name=\"q\" value=\"{}\"><div style=\"margin-top:8px\"><button class=\"primary\">Search</button> <a href=\"/admin/{}/export/\">Export CSV</a> <span class=\"muted\">{} rows</span></div></form>",
        table,
        escape(&search),
        table,
        total
    ));
    let csrf = crate::auth::csrf_token(&headers).unwrap_or_default();
    body.push_str(&format!(
        "<form class=\"card\" method=\"post\" action=\"/admin/{table}/\"><input type=\"hidden\" name=\"csrfmiddlewaretoken\" value=\"{}\" disabled=\"false\" style=\"display:none\"><table><tr><th></th>",
        escape(&csrf)
    ));
    for column in &columns {
        body.push_str(&format!("<th>{}</th>", escape(&column.name)));
    }
    body.push_str("<th></th></tr>");
    for row in &rows {
        let id = row
            .try_get::<Option<String>, _>(primary.as_str())
            .ok()
            .flatten()
            .unwrap_or_default();
        let id_fallback = row
            .try_get::<Option<i64>, _>(primary.as_str())
            .ok()
            .flatten()
            .map(|value| value.to_string())
            .unwrap_or_default();
        let id = if id.is_empty() { id_fallback } else { id };
        let encoded_id: String = url::form_urlencoded::byte_serialize(id.as_bytes()).collect();
        body.push_str(&format!(
            "<tr><td><input type=\"checkbox\" name=\"ids\" value=\"{}\" disabled=\"false\"></td>",
            escape(&encoded_id)
        ));
        for column in &columns {
            let text = if sensitive_column(&column.name) {
                "[redacted]".to_string()
            } else {
                row.try_get::<Option<String>, _>(column.name.as_str())
                    .ok()
                    .flatten()
                    .or_else(|| {
                        row.try_get::<Option<i64>, _>(column.name.as_str())
                            .ok()
                            .flatten()
                            .map(|value| value.to_string())
                    })
                    .unwrap_or_default()
            };
            let text = if text.chars().count() > 160 {
                format!("{}…", text.chars().take(160).collect::<String>())
            } else {
                text
            };
            body.push_str(&format!("<td>{}</td>", escape(&text)));
        }
        body.push_str(&format!(
            "<td><a href=\"/admin/{}/{}/\">edit</a></td></tr>",
            table, encoded_id
        ));
    }
    body.push_str("</table><div style=\"margin-top:8px\"><button class=\"danger\" name=\"action\" value=\"delete_selected\" data-confirm=\"Delete selected records?\">Delete selected</button></div></form>");
    let mut links = Vec::new();
    for candidate in [page - 1, page, page + 1] {
        if candidate >= 1 && candidate <= pages {
            links.push(format!(
                "<a href=\"/admin/{}/?page={}&q={}\">{}</a>",
                table,
                candidate,
                url::form_urlencoded::byte_serialize(search.as_bytes()).collect::<String>(),
                candidate
            ));
        }
    }
    body.push_str(&format!(
        "<div class=\"card\"><span class=\"pill\">page {page} / {pages}</span> {}</div>",
        links.join(" ")
    ));
    Html(page_shell(&table, &body)).into_response()
}

pub async fn export_csv(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(table): Path<String>,
) -> Response {
    let user = match staff(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    if sensitive_table(&table) {
        return not_found();
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable("Identity pool is not configured.");
    };
    if let Err(response) = authorize(
        &state,
        pool,
        &user,
        &table,
        crate::admin_permissions::Action::View,
    )
    .await
    {
        return response;
    }
    let columns = match columns(&state, pool, &table).await {
        Ok(columns) => columns,
        Err(error) => return unavailable(&error),
    };
    if columns.is_empty() {
        return unavailable("Unknown table.");
    }
    let sql = format!("SELECT * FROM {table} ORDER BY 1 DESC LIMIT 5000");
    let rows: Vec<AnyRow> = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => return unavailable(&error.to_string()),
    };
    let mut csv = String::new();
    csv.push_str(
        &columns
            .iter()
            .map(|column| csv_cell(&column.name))
            .collect::<Vec<_>>()
            .join(","),
    );
    csv.push('\n');
    for row in rows {
        let cells = columns
            .iter()
            .map(|column| {
                if sensitive_column(&column.name) {
                    return "[redacted]".to_string();
                }
                row.try_get::<Option<String>, _>(column.name.as_str())
                    .ok()
                    .flatten()
                    .or_else(|| {
                        row.try_get::<Option<i64>, _>(column.name.as_str())
                            .ok()
                            .flatten()
                            .map(|value| value.to_string())
                    })
                    .unwrap_or_default()
            })
            .map(|value| csv_cell(&value))
            .collect::<Vec<_>>();
        csv.push_str(&cells.join(","));
        csv.push('\n');
    }
    (
        StatusCode::OK,
        [
            ("content-type", "text/csv; charset=utf-8"),
            (
                "content-disposition",
                &format!("attachment; filename=\"{}.csv\"", table),
            ),
        ],
        csv,
    )
        .into_response()
}

/// CSP keeps `script-src 'self'`, so confirmations cannot live in inline
/// `onclick` attributes. A small static script wires `data-confirm` buttons.
pub async fn admin_script() -> Response {
    let body = "document.addEventListener('DOMContentLoaded',function(){\n  document.querySelectorAll('[data-confirm]').forEach(function(button){\n    button.addEventListener('click',function(event){\n      if(!window.confirm(button.getAttribute('data-confirm'))){event.preventDefault();}\n    });\n  });\n});\n";
    (
        [
            (
                axum::http::header::CONTENT_TYPE,
                "application/javascript; charset=utf-8",
            ),
            (axum::http::header::CACHE_CONTROL, "public, max-age=3600"),
        ],
        body,
    )
        .into_response()
}

fn csv_cell(value: &str) -> String {
    // Spreadsheet apps execute a cell that starts with =, +, -, @, tab or CR.
    // Prefix an apostrophe so exported user data stays text instead of a
    // formula that can call external services or leak local data.
    let dangerous = value
        .trim_start_matches([' ', '\t', '\r', '\n'])
        .starts_with(['=', '+', '-', '@']);
    let escaped = if dangerous {
        format!("'{value}")
    } else {
        value.to_string()
    };
    if escaped.contains(',')
        || escaped.contains('"')
        || escaped.contains('\n')
        || escaped.contains('\r')
    {
        format!("\"{}\"", escaped.replace('"', "\"\""))
    } else {
        escaped
    }
}

pub async fn bulk(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(table): Path<String>,
    body: axum::body::Bytes,
) -> Response {
    let user = match staff(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    if sensitive_table(&table) {
        return not_found();
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable("Identity pool is not configured.");
    };
    if let Err(response) = authorize(
        &state,
        pool,
        &user,
        &table,
        crate::admin_permissions::Action::Change,
    )
    .await
    {
        return response;
    }
    let columns = match columns(&state, pool, &table).await {
        Ok(columns) => columns,
        Err(error) => return unavailable(&error),
    };
    let Some(primary) = columns.iter().find(|column| column.primary).cloned() else {
        return unavailable("Unknown table.");
    };
    let form: Vec<(String, String)> = url::form_urlencoded::parse(&body).into_owned().collect();
    let token = form
        .iter()
        .find(|(name, _)| name == "csrfmiddlewaretoken")
        .map(|(_, value)| value.as_str())
        .unwrap_or("");
    if let Err(response) = crate::auth::enforce_csrf_token(&headers, token) {
        return *response;
    }
    let action = form
        .iter()
        .find(|(name, _)| name == "action")
        .map(|(_, value)| value.as_str())
        .unwrap_or("");
    if action != "delete_selected" {
        return Redirect::to(&format!("/admin/{table}/")).into_response();
    }
    if let Err(response) = authorize(
        &state,
        pool,
        &user,
        &table,
        crate::admin_permissions::Action::Delete,
    )
    .await
    {
        return response;
    }
    let ids: Vec<String> = form
        .iter()
        .filter(|(name, _)| name == "ids")
        .map(|(_, value)| value.clone())
        .take(500)
        .collect();
    if ids.is_empty() {
        return Redirect::to(&format!("/admin/{table}/")).into_response();
    }
    let sql = format!(
        "DELETE FROM {table} WHERE CAST({} AS TEXT) = ?",
        primary.name
    );
    let mut deleted = 0_i64;
    for id in &ids {
        match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
            .bind(id)
            .execute(pool)
            .await
        {
            Ok(result) => deleted += result.rows_affected() as i64,
            Err(error) => return unavailable(&error.to_string()),
        }
    }
    record_admin_audit(
        &state,
        pool,
        user.id,
        &table,
        &ids.join(","),
        "delete_selected",
        json!({"count": deleted, "ids": ids.len()}),
    )
    .await;
    Redirect::to(&format!("/admin/{table}/")).into_response()
}

pub async fn detail(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((table, id)): Path<(String, String)>,
) -> Response {
    let user = match staff(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    if sensitive_table(&table) {
        return not_found();
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable("Identity pool is not configured.");
    };
    if let Err(response) = authorize(
        &state,
        pool,
        &user,
        &table,
        crate::admin_permissions::Action::View,
    )
    .await
    {
        return response;
    }
    let columns = match columns(&state, pool, &table).await {
        Ok(columns) => columns,
        Err(error) => return unavailable(&error),
    };
    let Some(primary) = columns
        .iter()
        .find(|column| column.primary)
        .map(|column| column.name.clone())
    else {
        return unavailable("Unknown table.");
    };
    let sql = format!("SELECT * FROM {table} WHERE CAST({primary} AS TEXT) = ? LIMIT 1");
    let row = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&id)
        .fetch_optional(pool)
        .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return unavailable("Record not found."),
        Err(error) => return unavailable(&error.to_string()),
    };
    let csrf = crate::auth::csrf_token(&headers).unwrap_or_default();
    let mut body = format!(
        "<nav class=\"crumbs\"><a href=\"/admin/\">Models</a> / <a href=\"/admin/{}/\">{}</a> / {}</nav><h2>{} #{}</h2><div class=\"card\"><form method=\"post\" action=\"/admin/{}/{}/\"><input type=\"hidden\" name=\"csrfmiddlewaretoken\" value=\"{}\" disabled=\"false\" style=\"display:none\">",
        table,
        escape(&table),
        escape(&table),
        escape(&title_case(table.trim_start_matches("core_"))),
        escape(&id),
        table,
        url::form_urlencoded::byte_serialize(id.as_bytes()).collect::<String>(),
        escape(&csrf)
    );
    for column in &columns {
        let read_only = column.primary || sensitive_column(&column.name);
        let value = if read_only {
            if sensitive_column(&column.name) {
                "[redacted]".to_string()
            } else {
                row.try_get::<Option<String>, _>(column.name.as_str())
                    .ok()
                    .flatten()
                    .unwrap_or_default()
            }
        } else {
            row.try_get::<Option<String>, _>(column.name.as_str())
                .ok()
                .flatten()
                .or_else(|| {
                    row.try_get::<Option<i64>, _>(column.name.as_str())
                        .ok()
                        .flatten()
                        .map(|value| value.to_string())
                })
                .unwrap_or_default()
        };
        if read_only {
            body.push_str(&format!(
                "<div class=\"row\"><label>{}</label><span>{}</span></div>",
                escape(&column.name),
                escape(&value)
            ));
        } else {
            body.push_str(&format!(
                "<div class=\"row\"><label>{}</label><input name=\"{}\" value=\"{}\"></div>",
                escape(&column.name),
                escape(&column.name),
                escape(&value)
            ));
        }
    }
    body.push_str("<button class=\"primary\">Save</button> <button class=\"danger\" name=\"action\" value=\"delete\" data-confirm=\"Delete this record?\">Delete</button></form></div>");
    body.push_str(&history_card(pool, &table, &id).await);
    Html(page_shell(&table, &body)).into_response()
}

async fn history_card(pool: &sqlx::AnyPool, table: &str, id: &str) -> String {
    let rows: Vec<AnyRow> = match sqlx::query(
        "SELECT event_type, actor_id, metadata, CAST(created_at AS TEXT) AS created_at FROM core_auditevent \
         WHERE resource_type = ? AND resource_id = ? ORDER BY created_at DESC LIMIT 20",
    )
    .bind(table)
    .bind(id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => return format!("<div class=\"card\">history error: {error}</div>"),
    };
    if rows.is_empty() {
        return "<div class=\"card\"><h3>History</h3><p class=\"muted\">No recorded changes.</p></div>".into();
    }
    let mut body = String::from("<div class=\"card\"><h3>History</h3><table><tr><th>Event</th><th>Actor</th><th>Metadata</th><th>When</th></tr>");
    for row in rows {
        let event: String = row.try_get("event_type").unwrap_or_default();
        let actor: Option<i64> = row.try_get("actor_id").ok();
        let metadata: String = row.try_get("metadata").unwrap_or_default();
        let created: String = row.try_get("created_at").unwrap_or_default();
        let metadata = if metadata.chars().count() > 300 {
            format!("{}…", metadata.chars().take(300).collect::<String>())
        } else {
            metadata
        };
        body.push_str(&format!(
            "<tr><td>{}</td><td>{}</td><td>{}</td><td>{}</td></tr>",
            escape(&event),
            actor.map(|value| value.to_string()).unwrap_or_default(),
            escape(&metadata),
            escape(&created)
        ));
    }
    body.push_str("</table></div>");
    body
}

pub async fn update(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((table, id)): Path<(String, String)>,
    body: axum::body::Bytes,
) -> Response {
    let user = match staff(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    if sensitive_table(&table) {
        return not_found();
    }
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable("Identity pool is not configured.");
    };
    if let Err(response) = authorize(
        &state,
        pool,
        &user,
        &table,
        crate::admin_permissions::Action::Change,
    )
    .await
    {
        return response;
    }
    let columns = match columns(&state, pool, &table).await {
        Ok(columns) => columns,
        Err(error) => return unavailable(&error),
    };
    let Some(primary) = columns.iter().find(|column| column.primary).cloned() else {
        return unavailable("Unknown table.");
    };
    let form: BTreeMap<String, String> = url::form_urlencoded::parse(&body).into_owned().collect();
    let token = form
        .get("csrfmiddlewaretoken")
        .map(String::as_str)
        .unwrap_or("");
    if let Err(response) = crate::auth::enforce_csrf_token(&headers, token) {
        return *response;
    }
    if form.get("action").map(String::as_str) == Some("delete") {
        if let Err(response) = authorize(
            &state,
            pool,
            &user,
            &table,
            crate::admin_permissions::Action::Delete,
        )
        .await
        {
            return response;
        }
        let sql = format!(
            "DELETE FROM {table} WHERE CAST({} AS TEXT) = ?",
            primary.name
        );
        match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
            .bind(&id)
            .execute(pool)
            .await
        {
            Ok(_) => {}
            Err(error) => return unavailable(&error.to_string()),
        }
        record_admin_audit(&state, pool, user.id, &table, &id, "delete", json!({})).await;
        return Redirect::to(&format!("/admin/{table}/")).into_response();
    }
    let editable: Vec<&Column> = columns
        .iter()
        .filter(|column| !column.primary && !sensitive_column(&column.name))
        .collect();
    let mut assignments = Vec::new();
    let mut values = Vec::new();
    for column in &editable {
        let Some(value) = form.get(&column.name) else {
            continue;
        };
        let placeholder = if is_postgres(&state) {
            cast_placeholder(column, values.len() + 1)
        } else {
            "?".to_string()
        };
        assignments.push(format!("{} = {placeholder}", column.name));
        values.push(value.clone());
    }
    if assignments.is_empty() {
        return Redirect::to(&format!("/admin/{table}/{id}/")).into_response();
    }
    let mut sql = format!("UPDATE {table} SET {}", assignments.join(", "));
    sql.push_str(" WHERE CAST(");
    sql.push_str(&primary.name);
    sql.push_str(" AS TEXT) = ?");
    let mut query = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()));
    for value in &values {
        query = query.bind(value);
    }
    query = query.bind(&id);
    if let Err(error) = query.execute(pool).await {
        return unavailable(&error.to_string());
    }
    let changed = editable
        .iter()
        .filter(|column| form.contains_key(&column.name))
        .map(|column| column.name.clone())
        .collect::<Vec<_>>();
    record_admin_audit(
        &state,
        pool,
        user.id,
        &table,
        &id,
        "update",
        json!({"fields": changed}),
    )
    .await;
    Redirect::to(&format!("/admin/{table}/{id}/")).into_response()
}

async fn record_admin_audit(
    state: &AppState,
    pool: &sqlx::AnyPool,
    user_id: i64,
    table: &str,
    id: &str,
    action: &str,
    metadata: Value,
) {
    let _ = crate::audit::record_event(
        pool,
        state.config.database_url.as_deref().unwrap_or(""),
        crate::audit::AuditEvent {
            tenant_id: None,
            project_id: None,
            event_type: "admin.record.changed",
            resource_type: table,
            resource_id: id,
            outcome: "success",
            actor_id: Some(user_id),
            request_id: "",
            remote_addr: None,
            user_agent: "",
            metadata: json!({"action": action, "values": metadata}),
        },
    )
    .await;
}

#[cfg(test)]
mod csv_tests {
    use super::csv_cell;

    #[test]
    fn formula_prefixes_are_neutralised() {
        let cell = csv_cell("=HYPERLINK(\"http://evil\")");
        assert!(cell.starts_with("\"'=HYPERLINK"));
        assert!(cell.contains("\"\"http://evil\"\""));
        assert_eq!(csv_cell("+1"), "'+1");
        assert_eq!(csv_cell("@cmd"), "'@cmd");
        assert_eq!(csv_cell("plain"), "plain");
        assert_eq!(csv_cell("a,b"), "\"a,b\"");
    }
}
