#![allow(clippy::result_large_err)]

use axum::body::Bytes;
use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use chrono::{SecondsFormat, Utc};
use serde_json::{json, Value};
use sqlx::{AnyPool, Row};

use crate::context::{authenticate, AuthError};
use crate::proxy::AppState;
use crate::tenancy::{is_postgres, normalize_timestamp, project_access, project_editor};

pub async fn list_threads(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    match project_access(pool, &tenant_id, &project_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return not_found(),
        Err(error) => return database_error(error),
    }
    let false_literal = if is_postgres(&state) { "FALSE" } else { "0" };
    let created = timestamp(&state, "thread", "created_at");
    let updated = timestamp(&state, "thread", "updated_at");
    let sql = format!(
        "SELECT CAST(thread.id AS TEXT) AS id, thread.title, \
         CAST(thread.project_id AS TEXT) AS project_id, \
         CAST(thread.model_config_id AS TEXT) AS model_config_id, \
         CAST(thread.archived AS INTEGER) AS archived_int, thread.execution_target, \
         thread.external_agent_id, thread.effort, thread.goal, \
         CAST(thread.plan_first AS INTEGER) AS plan_first_int, \
         {created} AS created, {updated} AS updated FROM core_agentchatthread thread \
         WHERE CAST(thread.tenant_id AS TEXT) = ? AND CAST(thread.project_id AS TEXT) = ? \
           AND thread.archived = {false_literal} ORDER BY thread.updated_at DESC LIMIT 50"
    );
    let rows = match sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(&tenant_id)
        .bind(&project_id)
        .fetch_all(pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => return database_error(error.to_string()),
    };
    let mut items = Vec::new();
    for row in &rows {
        let thread_id: String = row.try_get("id").unwrap_or_default();
        let record = thread_from_row(row);
        let mut payload = thread_json(&record);
        if let Ok(Some(last)) = last_message(pool, &state, &thread_id).await {
            payload["last_message"] = last;
        }
        items.push(payload);
    }
    Json(json!({"items": items})).into_response()
}

pub async fn create_thread(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    match project_editor(pool, &tenant_id, &project_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return forbidden(),
        Err(error) => return database_error(error),
    }
    let payload = match parse_object(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let title = match payload.get("title") {
        None => "New conversation".to_string(),
        Some(Value::String(value)) => value.trim().chars().take(200).collect(),
        Some(_) => {
            return legacy_error(
                "title must be a string.",
                StatusCode::BAD_REQUEST,
                "INVALID_TITLE",
            )
        }
    };
    let title = if title.is_empty() {
        "New conversation".to_string()
    } else {
        title
    };
    let postgres = crate::tenancy::is_postgres(&state);
    let mut execution_target = "cloud".to_string();
    if let Some(value) = payload.get("execution_target") {
        let target = value.as_str().unwrap_or("").trim();
        if !crate::execution_targets::is_known(target) {
            return legacy_error(
                "execution_target must be one of external_ai, cloud, eph, target or local.",
                StatusCode::BAD_REQUEST,
                "INVALID_EXECUTION_TARGET",
            );
        }
        match crate::execution_targets::availability(
            pool,
            postgres,
            &tenant_id,
            &project_id,
            target,
        )
        .await
        {
            Ok(state_row) if state_row.available => {}
            Ok(state_row) => {
                return legacy_error(
                    &state_row.detail,
                    StatusCode::CONFLICT,
                    "EXECUTION_TARGET_UNAVAILABLE",
                )
            }
            Err(error) => return database_error(error),
        }
        execution_target = target.to_string();
    }
    let external_agent_id = match crate::external_ai_gateway::selected_agent(
        pool,
        postgres,
        &tenant_id,
        &project_id,
        &execution_target,
        payload.get("external_agent_id").and_then(Value::as_str),
    )
    .await
    {
        Ok(agent) => agent,
        Err(failure) => return failure.response(),
    };
    let mut effort = "auto".to_string();
    if let Some(value) = payload.get("effort") {
        let effort_value = value.as_str().unwrap_or("").trim();
        if !matches!(effort_value, "auto" | "low") {
            return legacy_error(
                "effort must be auto or low.",
                StatusCode::BAD_REQUEST,
                "INVALID_EFFORT",
            );
        }
        effort = effort_value.to_string();
    }
    let goal = match payload.get("goal") {
        None => String::new(),
        Some(Value::String(value)) if value.chars().count() <= 500 => value.trim().to_string(),
        Some(_) => {
            return legacy_error(
                "goal must be a string of at most 500 characters.",
                StatusCode::BAD_REQUEST,
                "INVALID_GOAL",
            )
        }
    };
    let plan_first = payload
        .get("plan_first")
        .map(|value| value.as_bool().unwrap_or(false))
        .unwrap_or(false);
    let model_config_id = match model_id(&payload).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let model_config_id = match model_config_id {
        Some(id) => match visible_model(pool, &state, &tenant_id, user.id, &id).await {
            Ok(true) => Some(id),
            Ok(false) => return not_found(),
            Err(error) => return database_error(error),
        },
        None => match default_model(pool, &state, &tenant_id, user.id).await {
            Ok(id) => id,
            Err(error) => return database_error(error),
        },
    };
    let thread_id = uuid::Uuid::new_v4().to_string();
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let postgres = is_postgres(&state);
    // Boolean columns reject integer binds on PostgreSQL, so the flags travel
    // as dialect literals instead of bound parameters.
    let archived_literal = if postgres { "FALSE" } else { "0" };
    let plan_literal = match (plan_first, postgres) {
        (true, true) => "TRUE",
        (true, false) => "1",
        (false, true) => "FALSE",
        (false, false) => "0",
    };
    let timestamps = if postgres {
        "?::timestamptz, ?::timestamptz"
    } else {
        "?, ?"
    };
    let insert = format!(
        "INSERT INTO core_agentchatthread (id, tenant_id, project_id, created_by_id, title, \
         model_config_id, archived, execution_target, external_agent_id, effort, goal, plan_first, \
         created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, {archived_literal}, ?, ?, ?, ?, \
         {plan_literal}, {timestamps})"
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(insert))
        .bind(&thread_id)
        .bind(&tenant_id)
        .bind(&project_id)
        .bind(user.id)
        .bind(&title)
        .bind(&model_config_id)
        .bind(&execution_target)
        .bind(&external_agent_id)
        .bind(&effort)
        .bind(&goal)
        .bind(&now)
        .bind(&now)
        .execute(pool)
        .await
    {
        return database_error(error.to_string());
    }
    match thread_row(pool, &state, &thread_id).await {
        Ok(Some(record)) => (StatusCode::CREATED, Json(thread_json(&record))).into_response(),
        Ok(None) => not_found(),
        Err(error) => database_error(error),
    }
}

pub async fn get_thread(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let record = match thread_row(pool, &state, &thread_id).await {
        Ok(Some(record)) if chat_thread_allowed(pool, &record, user.id).await => record,
        Ok(_) => return not_found(),
        Err(error) => return database_error(error),
    };
    let mut payload = thread_json(&record);
    payload["messages"] = match messages(pool, &state, &thread_id).await {
        Ok(items) => Value::Array(items),
        Err(error) => return database_error(error),
    };
    payload["attachments"] = match attachments(pool, &state, &thread_id).await {
        Ok(items) => Value::Array(items),
        Err(error) => return database_error(error),
    };
    Json(payload).into_response()
}

pub async fn update_thread(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let record = match thread_row(pool, &state, &thread_id).await {
        Ok(Some(record)) if chat_thread_editable(pool, &record, user.id).await => record,
        Ok(_) => return not_found(),
        Err(error) => return database_error(error),
    };
    let payload = match parse_object(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let title = match payload.get("title") {
        None => record.title.clone(),
        Some(Value::String(value)) if !value.trim().is_empty() => {
            value.trim().chars().take(200).collect()
        }
        Some(_) => {
            return legacy_error(
                "title must be a non-empty string.",
                StatusCode::BAD_REQUEST,
                "INVALID_TITLE",
            )
        }
    };
    let archived = payload
        .get("archived")
        .map(|value| value.as_bool().unwrap_or(false))
        .unwrap_or(record.archived);
    let execution_target = match payload.get("execution_target") {
        None => record.execution_target.clone(),
        Some(value) => {
            let target = value.as_str().unwrap_or("").trim();
            if !crate::execution_targets::is_known(target) {
                return legacy_error(
                    "execution_target must be one of external_ai, cloud, eph, target or local.",
                    StatusCode::BAD_REQUEST,
                    "INVALID_EXECUTION_TARGET",
                );
            }
            let postgres = crate::tenancy::is_postgres(&state);
            match crate::execution_targets::availability(
                pool,
                postgres,
                &record.tenant_id,
                &record.project_id,
                target,
            )
            .await
            {
                Ok(state_row) if state_row.available => {}
                Ok(state_row) => {
                    return legacy_error(
                        &state_row.detail,
                        StatusCode::CONFLICT,
                        "EXECUTION_TARGET_UNAVAILABLE",
                    )
                }
                Err(error) => return database_error(error),
            }
            target.to_string()
        }
    };
    let external_agent_id = match crate::external_ai_gateway::selected_agent(
        pool,
        crate::tenancy::is_postgres(&state),
        &record.tenant_id,
        &record.project_id,
        &execution_target,
        payload
            .get("external_agent_id")
            .and_then(Value::as_str)
            .or(record.external_agent_id.as_deref()),
    )
    .await
    {
        Ok(agent) => agent,
        Err(failure) => return failure.response(),
    };
    let effort = match payload.get("effort") {
        None => record.effort.clone(),
        Some(value) => {
            let effort_value = value.as_str().unwrap_or("").trim();
            if !matches!(effort_value, "auto" | "low") {
                return legacy_error(
                    "effort must be auto or low.",
                    StatusCode::BAD_REQUEST,
                    "INVALID_EFFORT",
                );
            }
            effort_value.to_string()
        }
    };
    let goal = match payload.get("goal") {
        None => record.goal.clone(),
        Some(Value::String(value)) if value.chars().count() <= 500 => value.trim().to_string(),
        Some(_) => {
            return legacy_error(
                "goal must be a string of at most 500 characters.",
                StatusCode::BAD_REQUEST,
                "INVALID_GOAL",
            )
        }
    };
    let plan_first = payload
        .get("plan_first")
        .map(|value| value.as_bool().unwrap_or(false))
        .unwrap_or(record.plan_first);
    let model_config_id = match model_id(&payload).await {
        Ok(Some(id)) => match visible_model(pool, &state, &record.tenant_id, user.id, &id).await {
            Ok(true) => Some(id),
            Ok(false) => return not_found(),
            Err(error) => return database_error(error),
        },
        Ok(None) => record.model_config_id.clone(),
        Err(response) => return response,
    };
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(crate::sqldialect::chat_thread_update(
        is_postgres(&state),
        archived,
        plan_first,
    )))
    .bind(&title)
    .bind(&model_config_id)
    .bind(&execution_target)
    .bind(&external_agent_id)
    .bind(&effort)
    .bind(&goal)
    .bind(&now)
    .bind(&thread_id)
    .execute(pool)
    .await
    {
        return database_error(error.to_string());
    }
    match thread_row(pool, &state, &thread_id).await {
        Ok(Some(record)) => Json(thread_json(&record)).into_response(),
        Ok(None) => not_found(),
        Err(error) => database_error(error),
    }
}

pub async fn delete_thread(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let record = match thread_row(pool, &state, &thread_id).await {
        Ok(Some(record)) if chat_thread_editable(pool, &record, user.id).await => record,
        Ok(_) => return not_found(),
        Err(error) => return database_error(error),
    };
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error.to_string()),
    };
    for statement in [
        "DELETE FROM core_agentchatmessage WHERE CAST(thread_id AS TEXT) = ?",
        "DELETE FROM core_agentchatattachment WHERE CAST(thread_id AS TEXT) = ?",
        "DELETE FROM core_agentchatthread WHERE CAST(id AS TEXT) = ?",
    ] {
        if let Err(error) = sqlx::query(statement)
            .bind(&record.id)
            .execute(&mut *transaction)
            .await
        {
            let _ = transaction.rollback().await;
            return database_error(error.to_string());
        }
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error.to_string());
    }
    StatusCode::NO_CONTENT.into_response()
}

pub async fn list_messages(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let record = match thread_row(pool, &state, &thread_id).await {
        Ok(Some(record)) if chat_thread_allowed(pool, &record, user.id).await => record,
        Ok(_) => return not_found(),
        Err(error) => return database_error(error),
    };
    let _ = record;
    match messages(pool, &state, &thread_id).await {
        Ok(items) => Json(json!({"items": items})).into_response(),
        Err(error) => database_error(error),
    }
}

#[derive(Clone)]
struct ChatModel {
    id: String,
    provider_id: String,
    provider_name: String,
    model_name: String,
    provider_type: String,
    auth_mode: String,
    base_url: String,
    credential_ref: String,
    config: Value,
    max_output_tokens: i64,
    context_window: i64,
    capabilities: Vec<String>,
    fallback_model_id: Option<String>,
    enabled: bool,
}

fn string_list(value: Option<String>) -> Vec<String> {
    value
        .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        .and_then(|value| value.as_array().cloned())
        .map(|items| {
            items
                .into_iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

fn boolish(value: Option<Value>) -> bool {
    match value {
        Some(Value::Bool(value)) => value,
        Some(Value::Number(value)) => value.as_i64().unwrap_or(0) != 0,
        Some(Value::String(value)) => matches!(value.as_str(), "1" | "true" | "t"),
        _ => false,
    }
}

async fn chat_model(
    pool: &AnyPool,
    state: &AppState,
    tenant_id: &str,
    user_id: i64,
    model_id: &str,
) -> Result<Option<ChatModel>, String> {
    let true_literal = if is_postgres(state) { "TRUE" } else { "1" };
    let config_text = if is_postgres(state) {
        "CAST(provider.config AS TEXT)"
    } else {
        "provider.config"
    };
    let sql = format!(
        "SELECT CAST(config.id AS TEXT) AS id, CAST(provider.id AS TEXT) AS provider_id, \
         provider.name AS provider_name, config.model_name, provider.provider_type, \
         provider.auth_mode, provider.base_url, provider.credential_ref, \
         {config_text} AS config_text, config.max_output_tokens, \
         config.context_window, CAST(config.capabilities AS TEXT) AS capabilities, \
         CAST(config.fallback_model_id AS TEXT) AS fallback_model_id, \
         CAST(config.enabled AS INTEGER) AS model_enabled, \
         CAST(provider.enabled AS INTEGER) AS provider_enabled \
         FROM core_modelconfig config JOIN core_modelprovider provider \
           ON CAST(provider.id AS TEXT) = CAST(config.provider_id AS TEXT) \
         WHERE CAST(config.id AS TEXT) = ? AND config.enabled = {true_literal} \
           AND provider.enabled = {true_literal} \
           AND (CAST(provider.tenant_id AS TEXT) = ? OR provider.tenant_id IS NULL) \
           AND (provider.auth_mode <> 'user_account' OR provider.created_by_id = ?)"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(model_id)
        .bind(tenant_id)
        .bind(user_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(row.map(|row| ChatModel {
        id: row.try_get("id").unwrap_or_default(),
        provider_id: row.try_get("provider_id").unwrap_or_default(),
        provider_name: row.try_get("provider_name").unwrap_or_default(),
        model_name: row.try_get("model_name").unwrap_or_default(),
        provider_type: row.try_get("provider_type").unwrap_or_default(),
        auth_mode: row.try_get("auth_mode").unwrap_or_default(),
        base_url: row.try_get("base_url").unwrap_or_default(),
        credential_ref: row.try_get("credential_ref").unwrap_or_default(),
        config: parse_json(
            row.try_get::<Option<String>, _>("config_text")
                .ok()
                .flatten(),
        )
        .unwrap_or_else(|| json!({})),
        max_output_tokens: row.try_get::<i64, _>("max_output_tokens").unwrap_or(4096),
        context_window: row.try_get("context_window").unwrap_or(32768),
        capabilities: string_list(
            row.try_get::<Option<String>, _>("capabilities")
                .ok()
                .flatten(),
        ),
        fallback_model_id: row
            .try_get::<Option<String>, _>("fallback_model_id")
            .ok()
            .flatten()
            .filter(|value| !value.trim().is_empty()),
        enabled: boolish(
            row.try_get::<bool, _>("model_enabled")
                .ok()
                .map(Value::Bool)
                .or_else(|| row.try_get::<i64, _>("model_enabled").ok().map(Value::from)),
        ) && boolish(
            row.try_get::<bool, _>("provider_enabled")
                .ok()
                .map(Value::Bool)
                .or_else(|| {
                    row.try_get::<i64, _>("provider_enabled")
                        .ok()
                        .map(Value::from)
                }),
        ),
    }))
}

async fn chat_prompt(
    pool: &AnyPool,
    state: &AppState,
    thread: &ThreadRecord,
    context: &Value,
) -> Result<String, String> {
    let tenant_name = sqlx::query_scalar::<_, String>("SELECT name FROM core_tenant WHERE id = ?")
        .bind(&thread.tenant_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())?
        .unwrap_or_default();
    let project_name =
        sqlx::query_scalar::<_, String>("SELECT name FROM core_project WHERE id = ?")
            .bind(&thread.project_id)
            .fetch_optional(pool)
            .await
            .map_err(|error| error.to_string())?
            .unwrap_or_default();
    let _ = state;
    let mut lines = vec![
        "You are the Control Agent of AI-Agent-Stack, a multi-agent platform.".to_string(),
        "You own the delivery chain (Cloud Control, Target and EPH agents), the agent marketplace,"
            .to_string(),
        "the skill catalog and the plugin installs. Answer as that operator.".to_string(),
        format!("Tenant: {tenant_name}"),
        format!("Project: {project_name}"),
    ];
    if !thread.goal.trim().is_empty() {
        lines.push(format!("Goal of this task: {}", thread.goal.trim()));
    }
    if thread.plan_first {
        lines.push("Answer with an execution plan first: numbered steps, the owner of each step, then the risks.".to_string());
    }
    lines.push(crate::execution_targets::prompt_line(&thread.execution_target).to_string());
    if thread.effort == "low" {
        lines.push(
            "Reasoning level: low. Be brief, prefer the shortest answer that is still correct."
                .to_string(),
        );
    }
    if let Some(skills) = context.get("skills").and_then(Value::as_array) {
        if !skills.is_empty() {
            lines.push(format!(
                "Skills in scope for this conversation: {}",
                skills
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    if let Some(files) = context.get("attachments").and_then(Value::as_array) {
        if !files.is_empty() {
            lines.push(format!(
                "Files attached by the member: {}",
                files
                    .iter()
                    .filter_map(Value::as_str)
                    .collect::<Vec<_>>()
                    .join(", ")
            ));
        }
    }
    lines.push("Be concrete: name the resources, the commands and the next step.".to_string());
    Ok(lines.join("\n"))
}

async fn resolve_credential(
    pool: &AnyPool,
    state: &AppState,
    model: &ChatModel,
    user_id: i64,
) -> Result<String, Response> {
    let mut reference = model.credential_ref.clone();
    if model.auth_mode == "user_account" {
        reference = match sqlx::query_scalar::<_, String>(
            "SELECT credential_ref FROM core_provideraccountlink WHERE user_id = ? \
             AND CAST(provider_id AS TEXT) = ? AND status = 'linked' ORDER BY linked_at DESC LIMIT 1",
        )
        .bind(user_id)
        .bind(&model.provider_id)
        .fetch_optional(pool)
        .await
        {
            Ok(Some(value)) => value,
            Ok(None) => {
                return Err(legacy_error(
                    "Link your own account on this provider before using it.",
                    StatusCode::CONFLICT,
                    "MODEL_CREDENTIAL_MISSING",
                ))
            }
            Err(error) => return Err(database_error(error.to_string())),
        };
    }
    if reference.is_empty() {
        return Ok(String::new());
    }
    if let Some(name) = reference
        .strip_prefix("env://")
        .or_else(|| reference.strip_prefix("env:"))
    {
        return Ok(std::env::var(name).unwrap_or_default());
    }
    if let Some(secret_id) = reference.strip_prefix("member://") {
        let sealed = sqlx::query_scalar::<_, String>(
            "SELECT sealed_value FROM core_membercredentialsecret WHERE id = ? AND user_id = ?",
        )
        .bind(secret_id)
        .bind(user_id)
        .fetch_optional(pool)
        .await;
        let sealed = match sealed {
            Ok(Some(value)) => value,
            Ok(None) => {
                return Err(legacy_error(
                    "Your saved platform credential could not be read. Link the account again.",
                    StatusCode::CONFLICT,
                    "MODEL_CREDENTIAL_MISSING",
                ))
            }
            Err(error) => return Err(database_error(error.to_string())),
        };
        let Some(secret_key) = state.config.platform_secret_key.as_deref() else {
            return Err(unavailable());
        };
        return match crate::model_api::unseal_value(secret_key, &sealed, "member-credential-secret")
        {
            Ok(value) => Ok(value),
            Err(_) => Err(legacy_error(
                "Your saved platform credential could not be read. Link the account again.",
                StatusCode::CONFLICT,
                "MODEL_CREDENTIAL_MISSING",
            )),
        };
    }
    Ok(reference)
}

struct BudgetScope<'a> {
    tenant_id: &'a str,
    scope_ref: &'a str,
    idempotency_key: &'a str,
    exceeded_status: StatusCode,
    include_period: bool,
}

fn provider_http_error(model: &ChatModel, code: u16, detail: Option<String>) -> Response {
    let suffix = detail.map_or_else(String::new, |detail| format!(" Provider said: {detail}"));
    match code {
        401 | 403 => legacy_error(
            &format!(
                "{} rejected the account credential (HTTP {code}). Paste a new key from the platform's API page.{suffix}",
                model.provider_name
            ),
            StatusCode::FORBIDDEN,
            "MODEL_CREDENTIAL_REJECTED",
        ),
        404 => legacy_error(
            &format!(
                "{} returned HTTP 404 for model '{}'. The model id or endpoint path is not available to this account.{suffix}",
                model.provider_name, model.model_name
            ),
            StatusCode::BAD_GATEWAY,
            "MODEL_NOT_FOUND",
        ),
        429 => legacy_error(
            &format!(
                "{} reached its provider rate limit or account quota (HTTP 429). Check the provider's usage limits and billing before retrying.{suffix}",
                model.provider_name
            ),
            StatusCode::TOO_MANY_REQUESTS,
            "MODEL_PROVIDER_RATE_LIMITED",
        ),
        _ => legacy_error(
            &format!("The model provider returned HTTP {code}.{suffix}"),
            StatusCode::BAD_GATEWAY,
            "MODEL_PROVIDER_HTTP_ERROR",
        ),
    }
}

pub(crate) fn model_endpoint_is_allowed(base_url: &str) -> bool {
    model_endpoint_violation(base_url).is_none()
}

pub(crate) fn model_endpoint_violation(base_url: &str) -> Option<crate::model_endpoint::Violation> {
    model_endpoint_violation_in_allowlist(
        base_url,
        &std::env::var("MODEL_PROVIDER_ALLOWED_HOSTS").unwrap_or_default(),
        &std::env::var("LOCAL_MODEL_ALLOWED_HOSTS").unwrap_or_default(),
    )
}

fn model_endpoint_violation_in_allowlist(
    base_url: &str,
    remote: &str,
    local: &str,
) -> Option<crate::model_endpoint::Violation> {
    crate::model_endpoint::validate(base_url, remote, local).err()
}

#[cfg(test)]
fn model_endpoint_in_allowlist(base_url: &str, remote: &str, local: &str) -> bool {
    model_endpoint_violation_in_allowlist(base_url, remote, local).is_none()
}

fn gateway_preflight(
    model: &ChatModel,
    messages: &[Value],
    tools: &[Value],
) -> Result<(), Response> {
    if model.provider_type != "fake" {
        if let Some(violation) = model_endpoint_violation(&model.base_url) {
            return Err(legacy_error(
                &format!("{} ({})", violation.detail(), violation.reason()),
                StatusCode::BAD_GATEWAY,
                "MODEL_ENDPOINT_SCHEME_INVALID",
            ));
        }
    }
    if !model.enabled {
        return Err(legacy_error(
            "The selected model is disabled.",
            StatusCode::BAD_GATEWAY,
            "MODEL_DISABLED",
        ));
    }
    if !tools.is_empty() && !model.capabilities.iter().any(|item| item == "tools") {
        return Err(legacy_error(
            "The selected model is not configured for tool calling.",
            StatusCode::BAD_GATEWAY,
            "MODEL_CAPABILITY_MISSING",
        ));
    }
    let mut body = json!({
        "model": model.model_name,
        "messages": messages,
        "max_tokens": model.max_output_tokens,
    });
    if !tools.is_empty() {
        body["tools"] = json!(tools);
        body["tool_choice"] = json!("auto");
    }
    let request_bytes = serde_json::to_vec(&body)
        .map(|bytes| bytes.len())
        .unwrap_or(0);
    if request_bytes > 256 * 1024 {
        return Err(legacy_error(
            "The serialized model request exceeded the 256 KiB context limit.",
            StatusCode::BAD_GATEWAY,
            "MODEL_REQUEST_CONTEXT_TOO_LARGE",
        ));
    }
    let estimated_input_tokens = request_bytes.div_ceil(2) as i64;
    if model.context_window < 1
        || estimated_input_tokens + model.max_output_tokens > model.context_window
    {
        return Err(legacy_error(
            "The estimated prompt and reserved output exceed the model context window.",
            StatusCode::BAD_GATEWAY,
            "MODEL_CONTEXT_WINDOW_EXCEEDED",
        ));
    }
    Ok(())
}

struct ModelFallbackRequest<'a> {
    state: &'a AppState,
    pool: &'a AnyPool,
    tenant_id: &'a str,
    user_id: i64,
    model: &'a ChatModel,
    credential: &'a str,
    prompt: &'a str,
    history: &'a [Value],
    budget: BudgetScope<'a>,
    tools: &'a [Value],
}

async fn complete_model_with_fallback(
    request: ModelFallbackRequest<'_>,
) -> Result<(String, Value), Response> {
    let ModelFallbackRequest {
        state,
        pool,
        tenant_id,
        user_id,
        model,
        credential,
        prompt,
        history,
        budget,
        tools,
    } = request;
    let mut current = model.clone();
    let mut current_credential = credential.to_string();
    let mut attempted = std::collections::HashSet::new();
    attempted.insert(current.id.clone());
    let mut attempts: Vec<Value> = Vec::new();
    let mut fallback_id = model.fallback_model_id.clone();
    loop {
        let scope_ref = budget.scope_ref.to_string();
        let tenant = budget.tenant_id.to_string();
        let key = if attempts.is_empty() {
            budget.idempotency_key.to_string()
        } else {
            format!("{}:fallback:{}", budget.idempotency_key, attempts.len())
        };
        let result = complete_model(
            state,
            &current,
            &current_credential,
            prompt,
            history,
            BudgetScope {
                tenant_id: &tenant,
                scope_ref: &scope_ref,
                idempotency_key: &key,
                exceeded_status: budget.exceeded_status,
                include_period: budget.include_period,
            },
            tools,
        )
        .await;
        match result {
            Ok((content, mut usage)) => {
                if !attempts.is_empty() {
                    usage["fallback_attempts"] = json!(attempts);
                    usage["fallback_from"] =
                        json!(format!("{} / {}", model.provider_name, model.model_name));
                }
                return Ok((content, usage));
            }
            Err(response) => {
                let status = response.status();
                let retryable = matches!(status.as_u16(), 408 | 425 | 429 | 500..=599);
                let Some(next_id) = fallback_id.clone() else {
                    return Err(response);
                };
                if !retryable || attempted.contains(&next_id) || attempts.len() >= 3 {
                    return Err(response);
                }
                attempts.push(json!({
                    "provider": current.provider_name,
                    "model": current.model_name,
                    "status": status.as_u16(),
                }));
                attempted.insert(next_id.clone());
                let next = match chat_model(pool, state, tenant_id, user_id, &next_id).await {
                    Ok(Some(next)) => next,
                    _ => return Err(response),
                };
                let next_credential = match resolve_credential(pool, state, &next, user_id).await {
                    Ok(value) => value,
                    Err(_) => return Err(response),
                };
                fallback_id = next.fallback_model_id.clone();
                current = next;
                current_credential = next_credential;
            }
        }
    }
}

async fn complete_model(
    state: &AppState,
    model: &ChatModel,
    credential: &str,
    prompt: &str,
    history: &[Value],
    budget: BudgetScope<'_>,
    tools: &[Value],
) -> Result<(String, Value), Response> {
    gateway_preflight(model, history, tools)?;
    if model.provider_type == "fake" {
        let answered = history
            .iter()
            .any(|message| message.get("role").and_then(Value::as_str) == Some("tool"));
        let calls = if answered {
            json!([])
        } else {
            model
                .config
                .get("tool_calls")
                .filter(|value| value.as_array().is_some_and(|items| !items.is_empty()))
                .cloned()
                .unwrap_or_else(|| json!([]))
        };
        let content = if answered {
            model
                .config
                .get("final_response")
                .or_else(|| model.config.get("response"))
                .and_then(Value::as_str)
                .unwrap_or("Fake model response")
                .to_string()
        } else if calls.as_array().is_some_and(|items| !items.is_empty()) {
            String::new()
        } else {
            model
                .config
                .get("response")
                .and_then(Value::as_str)
                .unwrap_or("Fake model response")
                .to_string()
        };
        let usage = json!({
            "content": content,
            "input_tokens": 0,
            "output_tokens": 0,
            "provider": model.provider_name,
            "model": model.model_name,
            "latency_ms": 0,
            "tool_calls": calls,
            "fallback_attempts": [],
        });
        return Ok((content, usage));
    }
    let mut messages = vec![json!({"role": "system", "content": prompt})];
    for message in history {
        let role = message.get("role").and_then(Value::as_str).unwrap_or("");
        let content = message.get("content").and_then(Value::as_str).unwrap_or("");
        match role {
            "user" if !content.is_empty() => {
                messages.push(json!({"role": role, "content": content}))
            }
            "assistant" => {
                let mut entry = json!({"role": role, "content": if content.is_empty() { Value::Null } else { json!(content) }});
                if let Some(calls) = message
                    .get("tool_calls")
                    .filter(|calls| calls.as_array().is_some_and(|items| !items.is_empty()))
                {
                    entry["tool_calls"] = calls.clone();
                }
                if entry["content"].is_null() && entry.get("tool_calls").is_none() {
                    continue;
                }
                messages.push(entry);
            }
            "tool" if !content.is_empty() => messages.push(json!({
                "role": role,
                "tool_call_id": message.get("tool_call_id").cloned().unwrap_or(Value::Null),
                "content": content,
            })),
            _ => {}
        }
    }
    let body = {
        let mut body = json!({
            "model": model.model_name,
            "messages": messages,
            "max_tokens": model.max_output_tokens,
        });
        if !tools.is_empty() {
            body["tools"] = json!(tools);
            body["tool_choice"] = json!("auto");
        }
        body
    };
    let local_model =
        model.base_url.starts_with("http://") && model_endpoint_is_allowed(&model.base_url);
    let (call_base, call_client) = if model.provider_type == "fake" || local_model {
        (
            model.base_url.trim_end_matches('/').to_string(),
            state.client.clone(),
        )
    } else {
        // Re-validate at call time (not only on save) and pin the resolved
        // public address so a rewritten row or DNS rebinding cannot reach an
        // internal service through the model gateway.
        let (base, addresses) = match crate::plugin_host_guard::validate_public_endpoint(
            &model.base_url,
            "model base_url",
        )
        .await
        {
            Ok(endpoint) => endpoint,
            Err((code, message)) => {
                return Err(legacy_error(
                    &message,
                    StatusCode::BAD_GATEWAY,
                    if code == "PLUGIN_HOST_REJECTED" {
                        "MODEL_ENDPOINT_PRIVATE_ADDRESS"
                    } else {
                        "MODEL_ENDPOINT_INVALID"
                    },
                ));
            }
        };
        let client = match crate::plugin_host_guard::pinned_client_builder(&base, &addresses)
            .and_then(|builder| {
                builder
                    .timeout(std::time::Duration::from_secs(30))
                    .build()
                    .map_err(|error| error.to_string())
            }) {
            Ok(client) => client,
            Err(error) => {
                return Err(legacy_error(
                    &error,
                    StatusCode::BAD_GATEWAY,
                    "MODEL_ENDPOINT_INVALID",
                ));
            }
        };
        (base, client)
    };
    let url = format!("{call_base}/chat/completions");
    let mut request = call_client
        .post(&url)
        .header("Accept", "application/json")
        .timeout(std::time::Duration::from_secs(30))
        .json(&body);
    if !credential.is_empty() {
        request = request.header("Authorization", format!("Bearer {credential}"));
    }
    let estimated = serde_json::to_vec(&messages)
        .map(|bytes| bytes.len() as i64 / 4)
        .unwrap_or(0)
        + model.max_output_tokens.max(1);
    let pool = state.identity_pool.as_ref();
    let reservation = match pool {
        Some(pool) => match crate::token_guard::reserve_adhoc(
            pool,
            crate::tenancy::is_postgres(state),
            crate::token_guard::AdHocRequest {
                tenant_id: budget.tenant_id,
                scope_ref: budget.scope_ref,
                idempotency_key: budget.idempotency_key,
                requested_tokens: estimated.max(1),
            },
        )
        .await
        {
            Ok(reservation) => Some(reservation),
            Err(error) if error.starts_with("TENANT_TOKEN_BUDGET_EXCEEDED") => {
                let period = error
                    .split_once(':')
                    .map(|(_, detail)| detail.trim())
                    .and_then(|detail| detail.split_whitespace().next())
                    .filter(|period| matches!(*period, "daily" | "monthly"));
                let message = period.map_or_else(
                    || "Tenant token budget would be exceeded.".to_string(),
                    |period| format!("Tenant {period} token budget would be exceeded."),
                );
                return Err((
                    budget.exceeded_status,
                    Json(json!({
                        "error": {
                            "code": "TENANT_TOKEN_BUDGET_EXCEEDED",
                            "message": message,
                            "details": if budget.include_period {
                                period.map_or(json!({}), |period| json!({"period": period}))
                            } else {
                                json!({})
                            }
                        }
                    })),
                )
                    .into_response());
            }
            Err(_) => {
                return Err(legacy_error(
                    "Token reservation failed.",
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "TOKEN_RESERVATION_FAILED",
                ))
            }
        },
        None => None,
    };
    let started = std::time::Instant::now();
    let mut response = match request.send().await {
        Ok(response) => response,
        Err(_) => {
            if let (Some(pool), Some(reservation)) = (pool, reservation.as_ref()) {
                let _ = crate::token_guard::release(pool, reservation).await;
            }
            return Err(legacy_error(
                "The model provider could not be reached.",
                StatusCode::BAD_GATEWAY,
                "MODEL_PROVIDER_UNAVAILABLE",
            ));
        }
    };
    let status = response.status();
    if !status.is_success() {
        if let (Some(pool), Some(reservation)) = (pool, reservation.as_ref()) {
            let _ = crate::token_guard::release(pool, reservation).await;
        }
        let detail = response
            .text()
            .await
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
            .and_then(|document| {
                document
                    .pointer("/error/message")
                    .and_then(Value::as_str)
                    .map(|message| message.chars().take(240).collect::<String>())
            });
        return Err(provider_http_error(model, status.as_u16(), detail));
    }
    const MAX_RESPONSE_BYTES: usize = 16 * 1024 * 1024;
    let mut raw = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if raw.len() + chunk.len() > MAX_RESPONSE_BYTES {
                    if let (Some(pool), Some(reservation)) = (pool, reservation.as_ref()) {
                        let _ = crate::token_guard::release(pool, reservation).await;
                    }
                    return Err(legacy_error(
                        "The model provider response exceeded the 16 MiB limit.",
                        StatusCode::BAD_GATEWAY,
                        "MODEL_PROVIDER_RESPONSE_TOO_LARGE",
                    ));
                }
                raw.extend_from_slice(&chunk);
            }
            Ok(None) => break,
            Err(_) => {
                if let (Some(pool), Some(reservation)) = (pool, reservation.as_ref()) {
                    let _ = crate::token_guard::release(pool, reservation).await;
                }
                return Err(legacy_error(
                    "The model provider returned an invalid response.",
                    StatusCode::BAD_GATEWAY,
                    "MODEL_PROVIDER_INVALID_RESPONSE",
                ));
            }
        }
    }
    let document: Value = match serde_json::from_slice(&raw) {
        Ok(document) => document,
        Err(_) => {
            if let (Some(pool), Some(reservation)) = (pool, reservation.as_ref()) {
                let _ = crate::token_guard::release(pool, reservation).await;
            }
            return Err(legacy_error(
                "The model provider returned an invalid response.",
                StatusCode::BAD_GATEWAY,
                "MODEL_PROVIDER_INVALID_RESPONSE",
            ));
        }
    };
    let content = document
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let calls = document
        .pointer("/choices/0/message/tool_calls")
        .cloned()
        .unwrap_or_else(|| json!([]));
    if content.is_empty() && calls.as_array().is_none_or(Vec::is_empty) {
        if let (Some(pool), Some(reservation)) = (pool, reservation.as_ref()) {
            let _ = crate::token_guard::release(pool, reservation).await;
        }
        return Err(legacy_error(
            "The model provider returned an empty response.",
            StatusCode::BAD_GATEWAY,
            "MODEL_PROVIDER_INVALID_RESPONSE",
        ));
    }
    let input_tokens = document
        .pointer("/usage/prompt_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    let output_tokens = document
        .pointer("/usage/completion_tokens")
        .and_then(Value::as_i64)
        .unwrap_or(0);
    if let (Some(pool), Some(reservation)) = (pool, reservation.as_ref()) {
        let consumed = (input_tokens + output_tokens).min(reservation.reserved_tokens);
        if crate::token_guard::settle(pool, reservation, consumed)
            .await
            .is_err()
        {
            return Err(legacy_error(
                "Token settlement failed.",
                StatusCode::INTERNAL_SERVER_ERROR,
                "TOKEN_SETTLEMENT_FAILED",
            ));
        }
    }
    let usage = json!({
        "content": content,
        "input_tokens": input_tokens,
        "output_tokens": output_tokens,
        "provider": model.provider_name,
        "model": model.model_name,
        "latency_ms": started.elapsed().as_millis() as u64,
        "tool_calls": calls,
        "fallback_attempts": [],
    });
    Ok((content, usage))
}

fn new_message_json(
    id: &str,
    role: &str,
    content: &str,
    author: Option<&str>,
    context: &Value,
    usage: &Value,
    tool_calls: &Value,
) -> Value {
    json!({
        "id": id,
        "role": role,
        "content": content,
        "context": context,
        "usage": usage,
        "tool_calls": tool_calls,
        "error_code": "",
        "created_at": normalize_timestamp(&Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false)),
        "author": author,
    })
}

pub async fn create_message(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let thread = match thread_row(pool, &state, &thread_id).await {
        Ok(Some(thread)) if chat_thread_editable(pool, &thread, user.id).await => thread,
        Ok(_) => return not_found(),
        Err(error) => return database_error(error),
    };
    let payload = match parse_object(&body) {
        Ok(payload) => payload,
        Err(response) => return response,
    };
    let content = match payload.get("content").and_then(Value::as_str) {
        Some(content) if !content.trim().is_empty() => content.trim().to_string(),
        _ => {
            return legacy_error(
                "content must be a non-empty string.",
                StatusCode::BAD_REQUEST,
                "INVALID_MESSAGE",
            )
        }
    };
    if content.chars().count() > 20000 {
        return legacy_error(
            "content must be at most 20000 characters.",
            StatusCode::BAD_REQUEST,
            "INVALID_MESSAGE",
        );
    }
    let context = match payload.get("context") {
        None | Some(Value::Null) => json!({
            "project_id": thread.project_id,
            "skills": [],
            "plugins": [],
            "attachments": [],
            "knowledge_documents": [],
        }),
        Some(Value::Object(map)) => Value::Object(map.clone()),
        Some(_) => {
            return legacy_error(
                "context must be an object.",
                StatusCode::BAD_REQUEST,
                "INVALID_CONTEXT",
            )
        }
    };
    if thread.execution_target == "external_ai" {
        return external_ai_turn(&state, pool, &headers, &thread, &user, &content, &context).await;
    }
    let requested_model = payload
        .get("model_config_id")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_string);
    let model_id = if let Some(model_id) = requested_model {
        match visible_model(pool, &state, &thread.tenant_id, user.id, &model_id).await {
            Ok(true) => {}
            Ok(false) => return not_found(),
            Err(error) => return database_error(error),
        }
        Some(model_id)
    } else if let Some(model_id) = thread.model_config_id.clone() {
        match visible_model(pool, &state, &thread.tenant_id, user.id, &model_id).await {
            Ok(true) => Some(model_id),
            Ok(false) => default_model(pool, &state, &thread.tenant_id, user.id)
                .await
                .ok()
                .flatten(),
            Err(error) => return database_error(error),
        }
    } else {
        match default_model(pool, &state, &thread.tenant_id, user.id).await {
            Ok(model) => model,
            Err(error) => return database_error(error),
        }
    };
    let Some(model_id) = model_id else {
        return legacy_error(
            "Configure a model provider for this tenant, or link your own account on a marketplace platform.",
            StatusCode::CONFLICT,
            "MODEL_NOT_CONFIGURED",
        );
    };
    let model = match chat_model(pool, &state, &thread.tenant_id, user.id, &model_id).await {
        Ok(Some(model)) => model,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error),
    };
    let credential = match resolve_credential(pool, &state, &model, user.id).await {
        Ok(credential) => credential,
        Err(response) => return response,
    };
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let user_message_id = uuid::Uuid::new_v4().to_string();
    let mut title = thread.title.clone();
    if title.is_empty() || title == "New conversation" {
        title = content
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(60)
            .collect();
    }
    let postgres = is_postgres(&state);
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error.to_string()),
    };
    let user_message_sql = format!(
        "INSERT INTO core_agentchatmessage (id, thread_id, role, content, author_id, context, \
         usage, tool_calls, error_code, created_at) VALUES (?, ?, 'user', ?, ?, ?, '{{}}', '[]', '', {})",
        crate::sqldialect::timestamp(postgres)
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(user_message_sql))
        .bind(&user_message_id)
        .bind(&thread.id)
        .bind(&content)
        .bind(user.id)
        .bind(serde_json::to_string(&context).unwrap_or_else(|_| "{}".to_string()))
        .bind(&now)
        .execute(&mut *transaction)
        .await
    {
        let _ = transaction.rollback().await;
        return database_error(error.to_string());
    }
    let thread_update_sql = format!(
        "UPDATE core_agentchatthread SET title = ?, model_config_id = ?, updated_at = {} \
         WHERE CAST(id AS TEXT) = ?",
        crate::sqldialect::timestamp(postgres)
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(thread_update_sql))
        .bind(&title)
        .bind(&model.id)
        .bind(&now)
        .bind(&thread.id)
        .execute(&mut *transaction)
        .await
    {
        let _ = transaction.rollback().await;
        return database_error(error.to_string());
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error.to_string());
    }
    let prompt = match chat_prompt(pool, &state, &thread, &context).await {
        Ok(prompt) => prompt,
        Err(error) => return database_error(error),
    };
    let mut history = match messages(pool, &state, &thread.id).await {
        Ok(items) => items
            .into_iter()
            .rev()
            .take(20)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>(),
        Err(error) => return database_error(error),
    };
    let chat_scope = format!("agent-chat:{}:{}", thread.id, user_message_id);
    let offered = crate::chat_tools::definitions_for(&thread.execution_target);
    let mut tool_log: Vec<Value> = Vec::new();
    let mut reply = String::new();
    let mut usage = json!({});
    for step in 0..4 {
        let step_scope = format!("{chat_scope}:{step}");
        let (content, reported) = match complete_model_with_fallback(ModelFallbackRequest {
            state: &state,
            pool,
            tenant_id: &thread.tenant_id,
            user_id: user.id,
            model: &model,
            credential: &credential,
            prompt: &prompt,
            history: &history,
            budget: BudgetScope {
                tenant_id: &thread.tenant_id,
                scope_ref: &chat_scope,
                idempotency_key: &step_scope,
                exceeded_status: StatusCode::PAYMENT_REQUIRED,
                include_period: false,
            },
            tools: &offered,
        })
        .await
        {
            Ok(result) => result,
            Err(response) => return response,
        };
        reply = content;
        usage = reported;
        let calls = usage
            .get("tool_calls")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        if calls.is_empty() {
            break;
        }
        history.push(json!({
            "role": "assistant",
            "content": reply,
            "tool_calls": calls,
        }));
        if !calls.is_empty() && offered.is_empty() {
            return legacy_error(
                "The model returned tool calls but this turn offered none.",
                StatusCode::BAD_GATEWAY,
                "MODEL_TOOL_CALLS_WITHOUT_TOOLS",
            );
        }
        if tool_log.len() + calls.len() > crate::chat_tools::MAX_TOOL_CALLS {
            return legacy_error(
                "This turn exceeded the tool-call budget.",
                StatusCode::BAD_GATEWAY,
                "MODEL_TOOL_CALL_BUDGET",
            );
        }
        for call in &calls {
            let name = call
                .pointer("/function/name")
                .and_then(Value::as_str)
                .unwrap_or("");
            let arguments: Value = call
                .pointer("/function/arguments")
                .and_then(Value::as_str)
                .and_then(|text| serde_json::from_str(text).ok())
                .unwrap_or_else(|| json!({}));
            if let Err(message) = crate::chat_tools::validate_call(name, &arguments) {
                return legacy_error(&message, StatusCode::BAD_GATEWAY, "MODEL_TOOL_CALL_INVALID");
            }
            let started = std::time::Instant::now();
            let scope = crate::chat_tools::ToolScope {
                state: Some(&state),
                pool,
                postgres: crate::tenancy::is_postgres(&state),
                tenant_id: &thread.tenant_id,
                project_id: &thread.project_id,
                thread_id: &thread.id,
                user_id: user.id,
                execution_target: &thread.execution_target,
            };
            let result = crate::chat_tools::execute(&scope, name, &arguments).await;
            let (ok, code) = match &result {
                Ok(_) => (true, Value::Null),
                Err((code, _)) => (false, json!(code)),
            };
            tool_log.push(json!({
                "name": name,
                "identifier": format!("platform.{}", name.trim_start_matches("stack_")),
                "kind": "platform",
                "arguments": arguments,
                "ok": ok,
                "code": code,
                "duration_ms": started.elapsed().as_millis() as u64,
            }));
            let payload = crate::chat_tools::bound_result(match result {
                Ok(value) => value,
                Err((code, message)) => json!({"ok": false, "code": code, "message": message}),
            });
            let call_id = call.get("id").and_then(Value::as_str).unwrap_or("");
            history.push(json!({
                "role": "tool",
                "tool_call_id": call_id,
                "content": serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string()),
            }));
        }
    }
    if let Some(object) = usage.as_object_mut() {
        object.insert("tools_offered".into(), json!(offered.len()));
        object.insert("tool_calls".into(), json!(tool_log.len()));
        object.insert("effort".into(), json!(thread.effort));
        object.insert("execution_target".into(), json!(thread.execution_target));
    }
    let assistant_id = uuid::Uuid::new_v4().to_string();
    let assistant_now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let usage_text = serde_json::to_string(&usage).unwrap_or_else(|_| "{}".to_string());
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error.to_string()),
    };
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(crate::sqldialect::chat_message_insert(
        postgres, true,
    )))
    .bind(&assistant_id)
    .bind(&thread.id)
    .bind(&reply)
    .bind(&usage_text)
    .bind(serde_json::to_string(&tool_log).unwrap_or_else(|_| "[]".to_string()))
    .bind(&assistant_now)
    .execute(&mut *transaction)
    .await
    {
        let _ = transaction.rollback().await;
        return database_error(error.to_string());
    }
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(crate::sqldialect::chat_thread_touch(
        postgres,
    )))
    .bind(&assistant_now)
    .bind(&thread.id)
    .execute(&mut *transaction)
    .await
    {
        let _ = transaction.rollback().await;
        return database_error(error.to_string());
    }
    if let Err(error) = sqlx::query(
        "UPDATE core_agentchatthread SET model_config_id = ? WHERE CAST(id AS TEXT) = ?",
    )
    .bind(&model.id)
    .bind(&thread.id)
    .execute(&mut *transaction)
    .await
    {
        let _ = transaction.rollback().await;
        return database_error(error.to_string());
    }
    if let Err(error) = crate::audit::record_event_in_transaction(
        &mut transaction,
        postgres,
        &crate::audit::AuditEvent {
            tenant_id: Some(&thread.tenant_id),
            project_id: Some(&thread.project_id),
            event_type: "agent.chat.message",
            resource_type: "agent_chat_thread",
            resource_id: &thread.id,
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
            metadata: json!({"thread_id": thread.id, "model_config_id": model.id}),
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
    let reply_context = json!({});
    let response = json!({
        "user": new_message_json(&user_message_id, "user", &content, Some(&user.username), &context, &json!({}), &json!([])),
        "assistant": new_message_json(&assistant_id, "assistant", &reply, None, &reply_context, &usage, &json!(tool_log)),
    });
    (StatusCode::CREATED, Json(response)).into_response()
}

/// One turn in the External AI boundary: no internal model is called and no
/// platform tool is offered. The external agent's answer is stored verbatim.
async fn external_ai_turn(
    state: &AppState,
    pool: &AnyPool,
    headers: &HeaderMap,
    thread: &ThreadRecord,
    user: &crate::context::SessionUser,
    content: &str,
    context: &Value,
) -> Response {
    let postgres = is_postgres(state);
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let user_message_id = uuid::Uuid::new_v4().to_string();
    let mut title = thread.title.clone();
    if title.is_empty() || title == "New conversation" {
        title = content
            .lines()
            .next()
            .unwrap_or("")
            .chars()
            .take(60)
            .collect();
    }
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error.to_string()),
    };
    let user_sql = format!(
        "INSERT INTO core_agentchatmessage (id, thread_id, role, content, author_id, context, \
         usage, tool_calls, error_code, created_at) VALUES (?, ?, 'user', ?, ?, ?, '{{}}', '[]', '', {})",
        crate::sqldialect::timestamp(postgres)
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(user_sql))
        .bind(&user_message_id)
        .bind(&thread.id)
        .bind(content)
        .bind(user.id)
        .bind(serde_json::to_string(context).unwrap_or_else(|_| "{}".to_string()))
        .bind(&now)
        .execute(&mut *transaction)
        .await
    {
        let _ = transaction.rollback().await;
        return database_error(error.to_string());
    }
    let touch_sql = format!(
        "UPDATE core_agentchatthread SET title = ?, updated_at = {} WHERE CAST(id AS TEXT) = ?",
        crate::sqldialect::timestamp(postgres)
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(touch_sql))
        .bind(&title)
        .bind(&now)
        .bind(&thread.id)
        .execute(&mut *transaction)
        .await
    {
        let _ = transaction.rollback().await;
        return database_error(error.to_string());
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error.to_string());
    }

    let idempotency = format!("chat:{}:{}", thread.id, user_message_id);
    let outcome = crate::external_ai_gateway::delegate(
        state,
        pool,
        &crate::external_ai_gateway::DelegationRequest {
            tenant_id: &thread.tenant_id,
            project_id: &thread.project_id,
            thread_id: &thread.id,
            prompt: content,
            idempotency_key: &idempotency,
            agent_id: thread.external_agent_id.as_deref(),
            user_id: user.id,
        },
    )
    .await;

    let assistant_id = uuid::Uuid::new_v4().to_string();
    let assistant_now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let (reply, error_code, usage) = match &outcome {
        Ok(value) => {
            let output = value
                .get("output")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string();
            (
                output,
                String::new(),
                json!({
                    "execution_target": "external_ai",
                    "external_task_id": value.get("task_id"),
                    "external_agent": value.get("agent"),
                    "external_status": value.get("status"),
                    "external_reused": value.get("reused"),
                    "latency_ms": value.get("latency_ms"),
                }),
            )
        }
        Err(failure) => {
            let failure_agent = match failure.task_id.as_deref() {
                Some(task_id) => sqlx::query_scalar::<_, String>(
                    "SELECT agent.name FROM core_externalagenttask task \
                     JOIN core_externalagent agent ON agent.id = task.agent_id \
                     WHERE CAST(task.id AS TEXT) = ?",
                )
                .bind(task_id)
                .fetch_optional(pool)
                .await
                .ok()
                .flatten(),
                None => None,
            };
            (
                format!(
                    "External AI delegation failed: {} ({})",
                    failure.message, failure.code
                ),
                failure.code.clone(),
                json!({
                    "execution_target": "external_ai",
                    "external_task_id": failure.task_id,
                    "external_agent": failure_agent,
                    "external_status": "failed",
                }),
            )
        }
    };
    let usage_text = serde_json::to_string(&usage).unwrap_or_else(|_| "{}".to_string());
    let mut transaction = match pool.begin().await {
        Ok(transaction) => transaction,
        Err(error) => return database_error(error.to_string()),
    };
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(
        crate::sqldialect::chat_message_insert_with_error(postgres),
    ))
    .bind(&assistant_id)
    .bind(&thread.id)
    .bind(&reply)
    .bind(&usage_text)
    .bind("[]")
    .bind(&error_code)
    .bind(&assistant_now)
    .execute(&mut *transaction)
    .await
    {
        let _ = transaction.rollback().await;
        return database_error(error.to_string());
    }
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(crate::sqldialect::chat_thread_touch(
        postgres,
    )))
    .bind(&assistant_now)
    .bind(&thread.id)
    .execute(&mut *transaction)
    .await
    {
        let _ = transaction.rollback().await;
        return database_error(error.to_string());
    }
    if let Err(error) = crate::audit::record_event_in_transaction(
        &mut transaction,
        postgres,
        &crate::audit::AuditEvent {
            tenant_id: Some(&thread.tenant_id),
            project_id: Some(&thread.project_id),
            event_type: "external_ai.delegation",
            resource_type: "agent_chat_thread",
            resource_id: &thread.id,
            outcome: if outcome.is_ok() {
                "success"
            } else {
                "failure"
            },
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
            metadata: json!({"thread_id": thread.id, "agent": usage.get("external_agent")}),
        },
    )
    .await
    {
        let _ = transaction.rollback().await;
        eprintln!("EXT_AUDIT_FAIL: {error}");
        return database_error(error);
    }
    if let Err(error) = transaction.commit().await {
        return database_error(error.to_string());
    }
    let mut assistant = new_message_json(
        &assistant_id,
        "assistant",
        &reply,
        None,
        &json!({}),
        &usage,
        &json!([]),
    );
    if let Some(object) = assistant.as_object_mut() {
        object.insert("error_code".to_string(), json!(error_code));
    }
    let response = json!({
        "user": new_message_json(&user_message_id, "user", content, Some(&user.username), context, &json!({}), &json!([])),
        "assistant": assistant,
    });
    (StatusCode::CREATED, Json(response)).into_response()
}

pub async fn chat_context(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    match project_access(pool, &tenant_id, &project_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return not_found(),
        Err(error) => return database_error(error),
    };
    let installation_rows = match sqlx::query(
        "SELECT CAST(installation.id AS TEXT) AS id, plugin.plugin_key, plugin.name, \
         installation.plugin_version, plugin.protocol, \
         CAST(plugin.auth_required AS INTEGER) AS auth_required_int, \
         installation.credential_ref, \
         CASE WHEN plugin.protocol = 'mcp' THEN '[]' ELSE '[]' END AS ignored \
         FROM core_agentplugininstallation installation \
         JOIN core_agentplugindefinition plugin \
           ON CAST(plugin.id AS TEXT) = CAST(installation.plugin_id AS TEXT) \
         WHERE CAST(installation.tenant_id AS TEXT) = ? \
           AND CAST(installation.project_id AS TEXT) = ? AND installation.status = 'installed'",
    )
    .bind(&tenant_id)
    .bind(&project_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => return database_error(error.to_string()),
    };
    let mut plugins = Vec::new();
    let mut skills = Vec::new();
    for row in installation_rows {
        let installation_id: String = row.try_get("id").unwrap_or_default();
        plugins.push(json!({
            "id": installation_id,
            "key": row.try_get::<String, _>("plugin_key").unwrap_or_default(),
            "name": row.try_get::<String, _>("name").unwrap_or_default(),
            "version": row.try_get::<String, _>("plugin_version").unwrap_or_default(),
            "protocol": row.try_get::<String, _>("protocol").unwrap_or_default(),
            "auth_required": row.try_get::<i64, _>("auth_required_int").unwrap_or(0) != 0,
            "credential_configured": !row.try_get::<String, _>("credential_ref").unwrap_or_default().is_empty(),
        }));
        let granted = sqlx::query_scalar::<_, String>(
            "SELECT granted_capabilities FROM core_agentplugininstallation WHERE CAST(id AS TEXT) = ?",
        )
        .bind(&installation_id)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten()
        .and_then(|value| serde_json::from_str::<Value>(&value).ok())
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default();
        for capability in granted {
            if let Some(name) = capability.as_str() {
                skills.push(json!({"id": name, "name": name, "installation_id": installation_id}));
            }
        }
    }
    let projects = match sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, name, slug FROM core_project \
         WHERE CAST(tenant_id AS TEXT) = ? ORDER BY name",
    )
    .bind(&tenant_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => return database_error(error.to_string()),
    };
    let project_items: Vec<Value> = projects
        .iter()
        .map(|row| {
            json!({
                "id": row.try_get::<String, _>("id").unwrap_or_default(),
                "name": row.try_get::<String, _>("name").unwrap_or_default(),
                "slug": row.try_get::<String, _>("slug").unwrap_or_default(),
            })
        })
        .collect();
    let mut project_payload = json!({});
    if let Some(item) = project_items
        .iter()
        .find(|item| item.get("id").and_then(Value::as_str) == Some(project_id.as_str()))
    {
        project_payload = item.clone();
    }
    let installed_keys: Vec<String> = plugins
        .iter()
        .filter_map(|plugin| {
            plugin
                .get("key")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let definition_rows = match sqlx::query(
        "SELECT CAST(plugin.id AS TEXT) AS id, plugin.plugin_key, plugin.name, \
         plugin.description, plugin.protocol, CAST(plugin.enabled AS INTEGER) AS enabled_int, \
         CAST(plugin.auth_required AS INTEGER) AS auth_required_int, plugin.capabilities \
         FROM core_agentplugindefinition plugin WHERE CAST(plugin.tenant_id AS TEXT) = ? \
         ORDER BY plugin.name",
    )
    .bind(&tenant_id)
    .fetch_all(pool)
    .await
    {
        Ok(rows) => rows,
        Err(error) => return database_error(error.to_string()),
    };
    let mut catalog = Vec::new();
    for row in definition_rows {
        let key: String = row.try_get("plugin_key").unwrap_or_default();
        if installed_keys.contains(&key) {
            continue;
        }
        let capabilities = parse_json(
            row.try_get::<Option<String>, _>("capabilities")
                .ok()
                .flatten(),
        )
        .and_then(|value| value.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|entry| {
            entry
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect::<Vec<String>>();
        catalog.push(json!({
            "key": key,
            "name": row.try_get::<String, _>("name").unwrap_or_default(),
            "description": row.try_get::<String, _>("description").unwrap_or_default(),
            "protocol": row.try_get::<String, _>("protocol").unwrap_or_default(),
            "enabled": row.try_get::<i64, _>("enabled_int").unwrap_or(0) != 0,
            "auth_required": row.try_get::<i64, _>("auth_required_int").unwrap_or(0) != 0,
            "capabilities": capabilities,
        }));
    }
    let models = match visible_models(pool, &state, &tenant_id, user.id).await {
        Ok(models) => models,
        Err(error) => return database_error(error),
    };
    let default_model_id = default_model(pool, &state, &tenant_id, user.id)
        .await
        .unwrap_or(None);
    Json(json!({
        "project": project_payload,
        "projects": project_items,
        "skills": skills,
        "plugins": plugins,
        "catalog": catalog,
        "models": models,
        "default_model_id": default_model_id,
    }))
    .into_response()
}

struct ThreadRecord {
    id: String,
    tenant_id: String,
    project_id: String,
    title: String,
    model_config_id: Option<String>,
    archived: bool,
    execution_target: String,
    external_agent_id: Option<String>,
    effort: String,
    goal: String,
    plan_first: bool,
    created_at: Option<String>,
    updated_at: Option<String>,
}

fn thread_json(record: &ThreadRecord) -> Value {
    json!({
        "id": record.id,
        "title": record.title,
        "project_id": record.project_id,
        "model_config_id": record.model_config_id,
        "archived": record.archived,
        "execution_target": record.execution_target,
        "external_agent_id": record.external_agent_id,
        "effort": record.effort,
        "goal": record.goal,
        "plan_first": record.plan_first,
        "created_at": record.created_at.as_deref().map(normalize_timestamp),
        "updated_at": record.updated_at.as_deref().map(normalize_timestamp),
    })
}

async fn thread_row(
    pool: &AnyPool,
    state: &AppState,
    thread_id: &str,
) -> Result<Option<ThreadRecord>, String> {
    let created = timestamp(state, "thread", "created_at");
    let updated = timestamp(state, "thread", "updated_at");
    let sql = format!(
        "SELECT CAST(thread.id AS TEXT) AS id, CAST(thread.tenant_id AS TEXT) AS tenant_id, \
         CAST(thread.project_id AS TEXT) AS project_id, thread.title, \
         CAST(thread.model_config_id AS TEXT) AS model_config_id, \
         CAST(thread.archived AS INTEGER) AS archived_int, thread.execution_target, \
         thread.external_agent_id, thread.effort, thread.goal, \
         CAST(thread.plan_first AS INTEGER) AS plan_first_int, \
         {created} AS created, {updated} AS updated FROM core_agentchatthread thread \
         WHERE CAST(thread.id AS TEXT) = ?"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(thread_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(row.map(|row| thread_from_row(&row)))
}

fn thread_from_row(row: &sqlx::any::AnyRow) -> ThreadRecord {
    ThreadRecord {
        id: row.try_get("id").unwrap_or_default(),
        tenant_id: row.try_get("tenant_id").unwrap_or_default(),
        project_id: row.try_get("project_id").unwrap_or_default(),
        title: row.try_get("title").unwrap_or_default(),
        model_config_id: row.try_get("model_config_id").ok(),
        archived: row.try_get::<i64, _>("archived_int").unwrap_or(0) != 0,
        execution_target: row.try_get("execution_target").unwrap_or_default(),
        external_agent_id: row.try_get("external_agent_id").ok(),
        effort: row.try_get("effort").unwrap_or_default(),
        goal: row.try_get("goal").unwrap_or_default(),
        plan_first: row.try_get::<i64, _>("plan_first_int").unwrap_or(0) != 0,
        created_at: row.try_get("created").ok(),
        updated_at: row.try_get("updated").ok(),
    }
}

async fn messages(pool: &AnyPool, state: &AppState, thread_id: &str) -> Result<Vec<Value>, String> {
    let created = timestamp(state, "message", "created_at");
    let context = json_text(state, "message.context");
    let usage = json_text(state, "message.usage");
    let tools = json_text(state, "message.tool_calls");
    let sql = format!(
        "SELECT CAST(message.id AS TEXT) AS id, message.role, message.content, \
         {context} AS context_text, {usage} AS usage_text, {tools} AS tools_text, \
         message.error_code, {created} AS created, author.username AS author \
         FROM core_agentchatmessage message LEFT JOIN platform_users author \
           ON author.id = message.author_id \
         WHERE CAST(message.thread_id AS TEXT) = ? ORDER BY message.created_at"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(thread_id)
        .fetch_all(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(rows
        .iter()
        .map(|row| {
            let created_at: Option<String> = row.try_get("created").ok();
            json!({
                "id": row.try_get::<String, _>("id").unwrap_or_default(),
                "role": row.try_get::<String, _>("role").unwrap_or_default(),
                "content": row.try_get::<String, _>("content").unwrap_or_default(),
                "context": parse_json(row.try_get::<Option<String>, _>("context_text").ok().flatten()).unwrap_or_else(|| json!({})),
                "usage": parse_json(row.try_get::<Option<String>, _>("usage_text").ok().flatten()).unwrap_or_else(|| json!({})),
                "tool_calls": parse_json(row.try_get::<Option<String>, _>("tools_text").ok().flatten()).unwrap_or_else(|| json!([])),
                "error_code": row.try_get::<String, _>("error_code").unwrap_or_default(),
                "created_at": created_at.as_deref().map(normalize_timestamp),
                "author": row.try_get::<Option<String>, _>("author").ok().flatten(),
            })
        })
        .collect())
}

async fn last_message(
    pool: &AnyPool,
    state: &AppState,
    thread_id: &str,
) -> Result<Option<Value>, String> {
    let created = timestamp(state, "message", "created_at");
    let sql = format!(
        "SELECT message.role, message.content, {created} AS created \
         FROM core_agentchatmessage message WHERE CAST(message.thread_id AS TEXT) = ? \
         ORDER BY message.created_at DESC LIMIT 1"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(thread_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(row.map(|row| {
        let content: String = row.try_get("content").unwrap_or_default();
        let created_at: Option<String> = row.try_get("created").ok();
        json!({
            "role": row.try_get::<String, _>("role").unwrap_or_default(),
            "content": content.chars().take(240).collect::<String>(),
            "created_at": created_at.as_deref().map(normalize_timestamp),
        })
    }))
}

async fn attachments(
    pool: &AnyPool,
    state: &AppState,
    thread_id: &str,
) -> Result<Vec<Value>, String> {
    let created = timestamp(state, "attachment", "created_at");
    let sql = format!(
        "SELECT CAST(attachment.id AS TEXT) AS id, attachment.filename, \
         attachment.content_type, attachment.size_bytes, {created} AS created \
         FROM core_agentchatattachment attachment \
         WHERE CAST(attachment.thread_id AS TEXT) = ? ORDER BY attachment.created_at"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(thread_id)
        .fetch_all(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(rows
        .iter()
        .map(|row| {
            let created_at: Option<String> = row.try_get("created").ok();
            json!({
                "id": row.try_get::<String, _>("id").unwrap_or_default(),
                "filename": row.try_get::<String, _>("filename").unwrap_or_default(),
                "content_type": row.try_get::<String, _>("content_type").unwrap_or_default(),
                "size_bytes": row.try_get::<i64, _>("size_bytes").unwrap_or_default(),
                "created_at": created_at.as_deref().map(normalize_timestamp),
            })
        })
        .collect())
}

async fn visible_models(
    pool: &AnyPool,
    state: &AppState,
    tenant_id: &str,
    user_id: i64,
) -> Result<Vec<Value>, String> {
    let postgres = is_postgres(state);
    let true_literal = if postgres { "TRUE" } else { "1" };
    let capabilities = if postgres {
        "CAST(config.capabilities AS TEXT)"
    } else {
        "config.capabilities"
    };
    let sql = format!(
        "SELECT CAST(config.id AS TEXT) AS id, CAST(provider.id AS TEXT) AS provider_id, \
         provider.name AS provider_name, provider.provider_type, provider.auth_mode, \
         provider.preset_key, provider.credential_ref, \
         config.display_name AS name, config.model_name, {capabilities} AS capabilities, \
         config.context_window, config.max_output_tokens \
         FROM core_modelconfig config JOIN core_modelprovider provider \
           ON CAST(provider.id AS TEXT) = CAST(config.provider_id AS TEXT) \
         WHERE config.enabled = {true_literal} AND provider.enabled = {true_literal} \
           AND (CAST(provider.tenant_id AS TEXT) = ? OR provider.tenant_id IS NULL) \
           AND (provider.auth_mode <> 'user_account' OR provider.created_by_id = ?) \
         ORDER BY provider.name, config.model_name"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(tenant_id)
        .bind(user_id)
        .fetch_all(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(rows
        .iter()
        .map(|row| {
            let auth_mode = row.try_get::<String, _>("auth_mode").unwrap_or_default();
            let preset_key = row.try_get::<String, _>("preset_key").unwrap_or_default();
            let credential_ref = row.try_get::<String, _>("credential_ref").unwrap_or_default();
            let model_name = row.try_get::<String, _>("model_name").unwrap_or_default();
            let display_name = row.try_get::<String, _>("name").unwrap_or_default();
            let ready = if auth_mode == "platform_pool" {
                credential_ref
                    .strip_prefix("env://")
                    .map(|name| std::env::var(name).map(|value| !value.trim().is_empty()).unwrap_or(false))
                    .unwrap_or(!credential_ref.is_empty())
            } else {
                true
            };
            let primary = crate::model_api::platform_primary_model(&preset_key)
                .map(|candidate| candidate == model_name)
                .unwrap_or(false);
            json!({
                "id": row.try_get::<String, _>("id").unwrap_or_default(),
                "provider_id": row.try_get::<String, _>("provider_id").unwrap_or_default(),
                "provider_name": row.try_get::<String, _>("provider_name").unwrap_or_default(),
                "provider_type": row.try_get::<String, _>("provider_type").unwrap_or_default(),
                "auth_mode": auth_mode,
                "preset_key": preset_key,
                "preset_priority": crate::model_api::platform_preset_priority(&preset_key),
                "primary_model": primary,
                "ready": ready,
                "name": display_name.clone(),
                "display_name": display_name,
                "model_name": model_name,
                "capabilities": parse_json(row.try_get::<Option<String>, _>("capabilities").ok().flatten()).unwrap_or_else(|| json!([])),
                "context_window": row.try_get::<i64, _>("context_window").unwrap_or_default(),
                "max_output_tokens": row.try_get::<i64, _>("max_output_tokens").unwrap_or_default(),
            })
        })
        .collect())
}

async fn visible_model(
    pool: &AnyPool,
    state: &AppState,
    tenant_id: &str,
    user_id: i64,
    model_id: &str,
) -> Result<bool, String> {
    let true_literal = if is_postgres(state) { "TRUE" } else { "1" };
    let sql = format!(
        "SELECT COUNT(*) FROM core_modelconfig config JOIN core_modelprovider provider \
           ON CAST(provider.id AS TEXT) = CAST(config.provider_id AS TEXT) \
         WHERE CAST(config.id AS TEXT) = ? AND config.enabled = {true_literal} \
           AND provider.enabled = {true_literal} \
           AND (CAST(provider.tenant_id AS TEXT) = ? OR provider.tenant_id IS NULL) \
           AND (provider.auth_mode <> 'user_account' OR provider.created_by_id = ?)"
    );
    let count = sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(model_id)
        .bind(tenant_id)
        .bind(user_id)
        .fetch_one(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(count > 0)
}

async fn default_model(
    pool: &AnyPool,
    state: &AppState,
    tenant_id: &str,
    user_id: i64,
) -> Result<Option<String>, String> {
    let models = visible_models(pool, state, tenant_id, user_id).await?;
    // User-linked accounts win, then workspace-wide providers. Within the
    // workspace pool, Doubao is the primary default and Qwen the fallback.
    let mut ranked: Vec<(u8, u16, u8, String)> = Vec::new();
    for model in models {
        if model.get("ready").and_then(Value::as_bool) == Some(false) {
            continue;
        }
        let provider_type = model
            .get("provider_type")
            .and_then(Value::as_str)
            .unwrap_or("");
        let auth_mode = model.get("auth_mode").and_then(Value::as_str).unwrap_or("");
        let preset_key = model
            .get("preset_key")
            .and_then(Value::as_str)
            .unwrap_or("");
        let model_name = model
            .get("model_name")
            .and_then(Value::as_str)
            .unwrap_or("");
        let tier = if auth_mode == "user_account" {
            let provider_id = model
                .get("provider_id")
                .and_then(Value::as_str)
                .unwrap_or("");
            let linked = sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM core_provideraccountlink \
                 WHERE CAST(provider_id AS TEXT) = ? AND user_id = ? AND revoked_at IS NULL",
            )
            .bind(provider_id)
            .bind(user_id)
            .fetch_one(pool)
            .await
            .unwrap_or(0);
            if linked > 0 {
                0
            } else {
                continue;
            }
        } else if auth_mode == "platform_pool" {
            1
        } else if provider_type == "fake" {
            3
        } else {
            2
        };
        let preset_rank = if auth_mode == "platform_pool" {
            crate::model_api::platform_preset_priority(preset_key)
        } else {
            99
        };
        let primary_rank =
            u8::from(crate::model_api::platform_primary_model(preset_key) != Some(model_name));
        ranked.push((
            tier,
            u16::from(preset_rank),
            primary_rank,
            model
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_string(),
        ));
    }
    ranked.sort();
    Ok(ranked.first().map(|(_, _, _, id)| id.clone()))
}

async fn model_id(payload: &Value) -> Result<Option<String>, Response> {
    match payload.get("model_config_id") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) if value.is_empty() => Ok(None),
        Some(Value::String(value)) if uuid::Uuid::parse_str(value).is_ok() => {
            Ok(Some(value.clone()))
        }
        Some(_) => Err(legacy_error(
            "model_config_id must be a UUID.",
            StatusCode::BAD_REQUEST,
            "INVALID_MODEL",
        )),
    }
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

async fn chat_thread_allowed(pool: &AnyPool, record: &ThreadRecord, user_id: i64) -> bool {
    if !tenant_member(pool, &record.tenant_id, user_id)
        .await
        .unwrap_or(false)
    {
        return false;
    }
    if record.project_id.is_empty() {
        return false;
    }
    project_access(pool, &record.tenant_id, &record.project_id, user_id)
        .await
        .unwrap_or(false)
}

async fn chat_thread_editable(pool: &AnyPool, record: &ThreadRecord, user_id: i64) -> bool {
    if !tenant_member(pool, &record.tenant_id, user_id)
        .await
        .unwrap_or(false)
    {
        return false;
    }
    if record.project_id.is_empty() {
        return false;
    }
    project_editor(pool, &record.tenant_id, &record.project_id, user_id)
        .await
        .unwrap_or(false)
}

async fn tenant_member(pool: &AnyPool, tenant_id: &str, user_id: i64) -> Result<bool, String> {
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

async fn require_user(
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
            tracing::error!(%message, "rust chat api could not resolve the session");
            Err(unavailable())
        }
    }
}

fn parse_object(body: &Bytes) -> Result<Value, Response> {
    match serde_json::from_slice::<Value>(body) {
        Ok(value) if value.is_object() => Ok(value),
        _ => Err(legacy_error(
            "Invalid JSON body.",
            StatusCode::BAD_REQUEST,
            "INVALID_REQUEST",
        )),
    }
}

fn legacy_error(message: &str, status: StatusCode, code: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message, "details": {}}})),
    )
        .into_response()
}

fn forbidden() -> Response {
    (
        StatusCode::FORBIDDEN,
        Json(json!({"detail": "Project editor permission required."})),
    )
        .into_response()
}

fn not_found() -> Response {
    (StatusCode::NOT_FOUND, Json(json!({"detail": "Not found."}))).into_response()
}

fn unavailable() -> Response {
    legacy_error(
        "The service is temporarily unavailable.",
        StatusCode::SERVICE_UNAVAILABLE,
        "UNAVAILABLE",
    )
}

fn database_error(error: String) -> Response {
    tracing::error!(%error, "rust chat api database operation failed");
    legacy_error(
        "The service is temporarily unavailable.",
        StatusCode::SERVICE_UNAVAILABLE,
        "DATABASE_ERROR",
    )
}

pub async fn test_model(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, model_id)): Path<(String, String)>,
    payload: Option<Json<Value>>,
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
    let model = match chat_model(pool, &state, &tenant_id, user.id, &model_id).await {
        Ok(Some(model)) => model,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error),
    };
    let linked_account = model.auth_mode == "user_account";
    if linked_account {
        if model.auth_mode == "user_account"
            && sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM core_provideraccountlink WHERE user_id = ? \
                 AND CAST(provider_id AS TEXT) = ? AND status = 'linked'",
            )
            .bind(user.id)
            .bind(&model.provider_id)
            .fetch_one(pool)
            .await
            .unwrap_or(0)
                == 0
        {
            return legacy_error(
                "Link your own account on this platform before testing its models.",
                StatusCode::FORBIDDEN,
                "PROVIDER_ACCOUNT_NOT_LINKED",
            );
        }
    } else if !crate::tenancy::tenant_admin(pool, &tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return legacy_error(
            "Tenant administrator permission required.",
            StatusCode::FORBIDDEN,
            "TENANT_ADMIN_REQUIRED",
        );
    }
    let credential = match resolve_credential(pool, &state, &model, user.id).await {
        Ok(credential) => credential,
        Err(response) => return response,
    };
    let messages = match payload
        .as_ref()
        .and_then(|Json(value)| value.get("messages"))
    {
        Some(Value::Array(messages)) if !messages.is_empty() => messages.clone(),
        Some(Value::Array(_)) => {
            return legacy_error(
                "messages must contain at least one message",
                StatusCode::BAD_REQUEST,
                "INVALID_MESSAGES",
            )
        }
        Some(_) => {
            return legacy_error(
                "messages must be a list",
                StatusCode::BAD_REQUEST,
                "INVALID_MESSAGES",
            )
        }
        None => vec![json!({
            "role": "user",
            "content": "Reply with a short connection test.",
        })],
    };
    let model_test_scope = format!("model-test:{}", model.id);
    let (content, usage) = match complete_model(
        &state,
        &model,
        &credential,
        "You are a model connectivity probe. Reply briefly.",
        &messages,
        BudgetScope {
            tenant_id: &tenant_id,
            scope_ref: &model_test_scope,
            idempotency_key: &model_test_scope,
            exceeded_status: StatusCode::TOO_MANY_REQUESTS,
            include_period: true,
        },
        &[],
    )
    .await
    {
        Ok(result) => result,
        Err(response) => {
            model_test_audit(
                &state,
                pool,
                &tenant_id,
                &headers,
                &model.id,
                "failure",
                json!({"error": "MODEL_PROVIDER_ERROR"}),
            )
            .await;
            return response;
        }
    };
    model_test_audit(
        &state,
        pool,
        &tenant_id,
        &headers,
        &model.id,
        "success",
        json!({"provider_id": model.provider_id, "model_name": model.model_name}),
    )
    .await;
    let mut result = usage;
    if linked_account {
        result["billing"] = json!("linked_account_free_quota");
    }
    result["content"] = json!(content);
    (StatusCode::OK, Json(result)).into_response()
}

async fn model_test_audit(
    state: &AppState,
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    headers: &HeaderMap,
    model_id: &str,
    outcome: &str,
    metadata: Value,
) {
    let Some(database_url) = state.config.database_url.as_deref() else {
        return;
    };
    let request_id = headers
        .get("x-request-id")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let user_agent = headers
        .get("user-agent")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let event = crate::audit::AuditEvent {
        tenant_id: Some(tenant_id),
        project_id: None,
        event_type: "model.config.tested",
        resource_type: "model_config",
        resource_id: model_id,
        outcome,
        actor_id: None,
        request_id,
        remote_addr: None,
        user_agent,
        metadata,
    };
    if let Err(error) = crate::audit::record_event(pool, database_url, event).await {
        tracing::error!(%error, "rust model test could not append the audit event");
    }
}

pub async fn list_attachments(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let thread = match thread_row(pool, &state, &thread_id).await {
        Ok(Some(thread)) if chat_thread_allowed(pool, &thread, user.id).await => thread,
        Ok(_) => return not_found(),
        Err(error) => return database_error(error),
    };
    match attachments(pool, &state, &thread.id).await {
        Ok(items) => (StatusCode::OK, Json(json!({"items": items}))).into_response(),
        Err(error) => database_error(error),
    }
}

pub async fn upload_attachment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(thread_id): Path<String>,
    body: Bytes,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let thread = match thread_row(pool, &state, &thread_id).await {
        Ok(Some(thread)) if chat_thread_editable(pool, &thread, user.id).await => thread,
        Ok(_) => return not_found(),
        Err(error) => return database_error(error),
    };
    let content_type = headers
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("");
    let part = match multipart_file(content_type, &body) {
        Ok(Some(part)) => part,
        Ok(None) => {
            return legacy_error(
                "A file part named file is required.",
                StatusCode::BAD_REQUEST,
                "FILE_REQUIRED",
            )
        }
        Err(message) => return legacy_error(message, StatusCode::BAD_REQUEST, "FILE_INVALID"),
    };
    if part.bytes.len() > 20 * 1024 * 1024 {
        return legacy_error(
            "Files must be at most 20 MB.",
            StatusCode::PAYLOAD_TOO_LARGE,
            "FILE_TOO_LARGE",
        );
    }
    let media_root = std::path::Path::new(&state.config.media_root);
    let relative = format!(
        "chat-attachments/{}/{}-{}",
        Utc::now().format("%Y/%m"),
        uuid::Uuid::new_v4(),
        safe_filename(&part.filename)
    );
    let target = media_root.join(&relative);
    if let Some(parent) = target.parent() {
        if let Err(error) = tokio::fs::create_dir_all(parent).await {
            return database_error(error.to_string());
        }
    }
    if let Err(error) = tokio::fs::write(&target, &part.bytes).await {
        return database_error(error.to_string());
    }
    let id = uuid::Uuid::new_v4().to_string();
    let filename = part.filename.chars().take(255).collect::<String>();
    let stored_type = part.content_type.chars().take(128).collect::<String>();
    let inserted = sqlx::query(
        "INSERT INTO core_agentchatattachment (id, thread_id, uploaded_by_id, filename, \
         content_type, size_bytes, file, created_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&thread.id)
    .bind(user.id)
    .bind(&filename)
    .bind(&stored_type)
    .bind(part.bytes.len() as i64)
    .bind(&relative)
    .bind(Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false))
    .execute(pool)
    .await;
    if let Err(error) = inserted {
        let _ = tokio::fs::remove_file(&target).await;
        return database_error(error.to_string());
    }
    (
        StatusCode::CREATED,
        Json(json!({
            "id": id,
            "filename": filename,
            "content_type": stored_type,
            "size_bytes": part.bytes.len() as i64,
            "created_at": normalize_timestamp(&Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false)),
        })),
    )
        .into_response()
}

pub async fn download_attachment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(attachment_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let owner = match attachment_owner(pool, &AttachmentKind::File, &attachment_id).await {
        Ok(Some(owner)) => owner,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error),
    };
    if !chat_attachment_allowed(pool, &owner, user.id).await {
        return not_found();
    }
    let bytes =
        match tokio::fs::read(std::path::Path::new(&state.config.media_root).join(&owner.file))
            .await
        {
            Ok(bytes) => bytes,
            Err(error) => {
                tracing::error!(%error, "rust chat api could not read the attachment");
                return not_found();
            }
        };
    let disposition = format!(
        "attachment; filename=\"{}\"",
        owner.filename.replace('"', "")
    );
    let mut response = (StatusCode::OK, bytes).into_response();
    if !owner.content_type.is_empty() {
        if let Ok(value) = axum::http::HeaderValue::from_str(&owner.content_type) {
            response
                .headers_mut()
                .insert(axum::http::header::CONTENT_TYPE, value);
        }
    }
    if let Ok(value) = axum::http::HeaderValue::from_str(&disposition) {
        response
            .headers_mut()
            .insert(axum::http::header::CONTENT_DISPOSITION, value);
    }
    response
}

pub async fn delete_attachment(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(attachment_id): Path<String>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    let owner = match attachment_owner(pool, &AttachmentKind::Delete, &attachment_id).await {
        Ok(Some(owner)) => owner,
        Ok(None) => return not_found(),
        Err(error) => return database_error(error),
    };
    if !chat_attachment_editable(pool, &owner, user.id).await {
        return not_found();
    }
    if let Err(error) =
        sqlx::query("DELETE FROM core_agentchatattachment WHERE CAST(id AS TEXT) = ?")
            .bind(&attachment_id)
            .execute(pool)
            .await
    {
        return database_error(error.to_string());
    }
    if !owner.file.is_empty() {
        let _ = tokio::fs::remove_file(
            std::path::Path::new(&state.config.media_root).join(&owner.file),
        )
        .await;
    }
    StatusCode::NO_CONTENT.into_response()
}

struct AttachmentOwner {
    tenant_id: String,
    project_id: String,
    file: String,
    filename: String,
    content_type: String,
}

enum AttachmentKind {
    File,
    Delete,
}

async fn chat_attachment_allowed(pool: &AnyPool, owner: &AttachmentOwner, user_id: i64) -> bool {
    if !tenant_member(pool, &owner.tenant_id, user_id)
        .await
        .unwrap_or(false)
    {
        return false;
    }
    if owner.project_id.is_empty() {
        return false;
    }
    project_access(pool, &owner.tenant_id, &owner.project_id, user_id)
        .await
        .unwrap_or(false)
}

async fn chat_attachment_editable(pool: &AnyPool, owner: &AttachmentOwner, user_id: i64) -> bool {
    if !tenant_member(pool, &owner.tenant_id, user_id)
        .await
        .unwrap_or(false)
    {
        return false;
    }
    if owner.project_id.is_empty() {
        return false;
    }
    project_editor(pool, &owner.tenant_id, &owner.project_id, user_id)
        .await
        .unwrap_or(false)
}

async fn attachment_owner(
    pool: &AnyPool,
    kind: &AttachmentKind,
    attachment_id: &str,
) -> Result<Option<AttachmentOwner>, String> {
    let columns = match kind {
        AttachmentKind::File => {
            "attachment.file, attachment.filename, attachment.content_type, thread.tenant_id, thread.project_id"
        }
        AttachmentKind::Delete => {
            "attachment.file, attachment.filename, attachment.content_type, thread.tenant_id, thread.project_id"
        }
    };
    let sql = format!(
        "SELECT {columns} FROM core_agentchatattachment attachment \
         JOIN core_agentchatthread thread ON CAST(thread.id AS TEXT) = CAST(attachment.thread_id AS TEXT) \
         WHERE CAST(attachment.id AS TEXT) = ?"
    );
    let row = sqlx::query(sqlx::AssertSqlSafe((sql).to_string()))
        .bind(attachment_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| error.to_string())?;
    Ok(row.map(|row| AttachmentOwner {
        tenant_id: row.try_get("tenant_id").unwrap_or_default(),
        project_id: row.try_get("project_id").unwrap_or_default(),
        file: row.try_get("file").unwrap_or_default(),
        filename: row.try_get("filename").unwrap_or_default(),
        content_type: row.try_get("content_type").unwrap_or_default(),
    }))
}

struct MultipartFile {
    filename: String,
    content_type: String,
    bytes: Vec<u8>,
}

fn safe_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    let mut cleaned = base
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || "._-".contains(character) {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    if cleaned.is_empty() {
        cleaned = "attachment".into();
    }
    cleaned.chars().take(180).collect()
}

fn multipart_file(content_type: &str, body: &[u8]) -> Result<Option<MultipartFile>, &'static str> {
    let Some(boundary) = content_type
        .split(';')
        .map(str::trim)
        .find_map(|part| part.strip_prefix("boundary="))
        .map(|value| value.trim_matches('"'))
    else {
        return Err("the multipart boundary is missing");
    };
    // RFC 2046 caps a boundary at 70 characters. A huge boundary would make
    // every delimiter scan compare thousands of bytes across the whole body.
    if boundary.is_empty()
        || boundary.len() > 70
        || boundary
            .chars()
            .any(|character| character.is_control() || character == ' ')
    {
        return Err("the multipart boundary is invalid");
    }
    let delimiter = format!("--{boundary}").into_bytes();
    let mut cursor = 0;
    while let Some(start) = find_bytes(body, &delimiter, cursor) {
        cursor = start + delimiter.len();
        if body.get(cursor..cursor + 2) == Some(b"--") {
            break;
        }
        if body.get(cursor..cursor + 2) == Some(b"\r\n") {
            cursor += 2;
        }
        let Some(header_end) = find_bytes(body, b"\r\n\r\n", cursor) else {
            break;
        };
        let headers = String::from_utf8_lossy(&body[cursor..header_end]).to_string();
        let content_start = header_end + 4;
        let Some(next) = find_bytes(body, &delimiter, content_start) else {
            break;
        };
        let mut content_end = next;
        // Only strip a CRLF that follows the part body. For an empty file part
        // the two bytes before the boundary belong to the header terminator;
        // subtracting them would make the slice start after its end and panic.
        if content_end >= content_start + 2 && &body[content_end - 2..content_end] == b"\r\n" {
            content_end -= 2;
        }
        let disposition = headers.lines().find(|line| {
            line.to_ascii_lowercase()
                .starts_with("content-disposition:")
        });
        let part_name = disposition
            .and_then(|line| {
                line.split(';')
                    .map(str::trim)
                    .find(|value| value.starts_with("name="))
            })
            .map(|value| value[5..].trim_matches('"').to_string());
        let filename = disposition
            .and_then(|line| {
                line.split(';')
                    .map(str::trim)
                    .find(|value| value.starts_with("filename="))
            })
            .map(|value| value[9..].trim_matches('"').to_string());
        if part_name.as_deref() == Some("file") {
            if let Some(filename) = filename.filter(|value| !value.is_empty()) {
                let part_type = headers
                    .lines()
                    .find(|line| line.to_ascii_lowercase().starts_with("content-type:"))
                    .map(|line| line[13..].trim().to_string())
                    .unwrap_or_default();
                return Ok(Some(MultipartFile {
                    filename,
                    content_type: part_type,
                    bytes: body[content_start..content_end].to_vec(),
                }));
            }
        }
        cursor = next;
    }
    Ok(None)
}

fn find_bytes(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    if needle.is_empty() || from >= haystack.len() {
        return None;
    }
    haystack[from..]
        .windows(needle.len())
        .position(|window| window == needle)
        .map(|position| from + position)
}

/// Execute one scheduled prompt inside a chat thread and persist both turns.
///
/// The scheduler reuses the same thread for every run; a missing thread is
/// created on the first run so the transcript survives provider failures.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn scheduled_run(
    pool: &AnyPool,
    state: &AppState,
    tenant_id: &str,
    project_id: &str,
    user_id: i64,
    thread_id: Option<&str>,
    title: &str,
    model_id: Option<&str>,
    prompt_text: &str,
    execution_target: &str,
    external_agent_id: Option<&str>,
    effort: &str,
    job_id: &str,
    trigger: &str,
) -> Result<(String, String, String, String), String> {
    let now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    let (thread, model_id) = if let Some(thread_id) = thread_id {
        let thread = thread_row(pool, state, thread_id)
            .await?
            .ok_or_else(|| "The scheduled thread no longer exists.".to_string())?;
        let model = model_id
            .map(str::to_string)
            .or_else(|| thread.model_config_id.clone());
        sqlx::query(
            "UPDATE core_agentchatthread SET execution_target = ?, external_agent_id = ?, \
             effort = ?, model_config_id = ?, updated_at = ? WHERE CAST(id AS TEXT) = ?",
        )
        .bind(execution_target)
        .bind(external_agent_id)
        .bind(effort)
        .bind(model.as_deref())
        .bind(&now)
        .bind(&thread.id)
        .execute(pool)
        .await
        .map_err(|error| error.to_string())?;
        let mut updated = thread;
        updated.execution_target = execution_target.to_string();
        updated.external_agent_id = external_agent_id.map(str::to_string);
        updated.effort = effort.to_string();
        updated.model_config_id = model.clone();
        (updated, model)
    } else {
        let model = match model_id {
            Some(model_id) => Some(model_id.to_string()),
            None => default_model(pool, state, tenant_id, user_id).await?,
        };
        let id = uuid::Uuid::new_v4().to_string();
        let postgres = is_postgres(state);
        let ts = crate::sqldialect::timestamp(postgres);
        let sql = format!(
            "INSERT INTO core_agentchatthread (id, tenant_id, project_id, created_by_id, title, \
             model_config_id, archived, execution_target, external_agent_id, effort, goal, \
             plan_first, created_at, updated_at) \
             VALUES (?, ?, ?, ?, ?, ?, {}, ?, ?, ?, '', {}, {ts}, {ts})",
            crate::sqldialect::boolean(postgres, false),
            crate::sqldialect::boolean(postgres, false)
        );
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(&id)
            .bind(tenant_id)
            .bind(project_id)
            .bind(user_id)
            .bind(title.chars().take(200).collect::<String>())
            .bind(model.as_deref())
            .bind(execution_target)
            .bind(external_agent_id)
            .bind(effort)
            .bind(&now)
            .bind(&now)
            .execute(pool)
            .await
            .map_err(|error| error.to_string())?;
        let thread = ThreadRecord {
            id,
            tenant_id: tenant_id.to_string(),
            project_id: project_id.to_string(),
            title: title.chars().take(200).collect(),
            model_config_id: model.clone(),
            archived: false,
            execution_target: execution_target.to_string(),
            external_agent_id: external_agent_id.map(str::to_string),
            effort: effort.to_string(),
            goal: String::new(),
            plan_first: false,
            created_at: Some(now.clone()),
            updated_at: Some(now.clone()),
        };
        (thread, model)
    };
    let user_message_id = uuid::Uuid::new_v4().to_string();
    let context = json!({"trigger": trigger, "scheduled_job_id": job_id});
    sqlx::query(sqlx::AssertSqlSafe(crate::sqldialect::chat_message_insert(
        is_postgres(state),
        false,
    )))
    .bind(&user_message_id)
    .bind(&thread.id)
    .bind(prompt_text)
    .bind(user_id)
    .bind(serde_json::to_string(&context).unwrap_or_else(|_| "{}".to_string()))
    .bind(&now)
    .execute(pool)
    .await
    .map_err(|error| error.to_string())?;
    sqlx::query(sqlx::AssertSqlSafe(crate::sqldialect::chat_thread_touch(
        is_postgres(state),
    )))
    .bind(&now)
    .bind(&thread.id)
    .execute(pool)
    .await
    .map_err(|error| error.to_string())?;

    let mut content = String::new();
    let mut usage = json!({});
    let mut tool_log: Vec<Value> = Vec::new();
    let mut error_code = String::new();
    match model_id.as_deref() {
        None => error_code = "MODEL_NOT_CONFIGURED".to_string(),
        Some(model_id) => match chat_model(pool, state, tenant_id, user_id, model_id).await {
            Ok(Some(model)) => {
                let credential = resolve_credential(pool, state, &model, user_id)
                    .await
                    .map_err(|_| "MODEL_CREDENTIAL_MISSING".to_string());
                match credential {
                    Err(code) => error_code = code,
                    Ok(credential) => {
                        let system = chat_prompt(pool, state, &thread, &json!({})).await?;
                        let mut history = vec![json!({"role": "user", "content": prompt_text})];
                        // One key per run: the message id keeps every slot
                        // chargeable, while a retry of the same slot settles once.
                        let scheduled_scope = format!("scheduled:{job_id}:{user_message_id}");
                        let offered = crate::chat_tools::definitions_for(&thread.execution_target);
                        for step in 0..4 {
                            let step_scope = format!("{scheduled_scope}:{step}");
                            match complete_model_with_fallback(ModelFallbackRequest {
                                state,
                                pool,
                                tenant_id,
                                user_id,
                                model: &model,
                                credential: &credential,
                                prompt: &system,
                                history: &history,
                                budget: BudgetScope {
                                    tenant_id,
                                    scope_ref: &scheduled_scope,
                                    idempotency_key: &step_scope,
                                    exceeded_status: StatusCode::PAYMENT_REQUIRED,
                                    include_period: false,
                                },
                                tools: &offered,
                            })
                            .await
                            {
                                Ok((reply, turn_usage)) => {
                                    content = reply;
                                    usage = turn_usage;
                                }
                                Err(_) => {
                                    error_code = "MODEL_PROVIDER_ERROR".to_string();
                                    break;
                                }
                            }
                            let calls = usage
                                .get("tool_calls")
                                .and_then(Value::as_array)
                                .cloned()
                                .unwrap_or_default();
                            if calls.is_empty() {
                                break;
                            }
                            history.push(json!({
                                "role": "assistant",
                                "content": content,
                                "tool_calls": calls,
                            }));
                            if tool_log.len() + calls.len() > crate::chat_tools::MAX_TOOL_CALLS {
                                error_code = "MODEL_TOOL_CALL_BUDGET".to_string();
                                break;
                            }
                            for call in &calls {
                                let name = call
                                    .pointer("/function/name")
                                    .and_then(Value::as_str)
                                    .unwrap_or("");
                                let arguments: Value = call
                                    .pointer("/function/arguments")
                                    .and_then(Value::as_str)
                                    .and_then(|text| serde_json::from_str(text).ok())
                                    .unwrap_or_else(|| json!({}));
                                if crate::chat_tools::validate_call(name, &arguments).is_err() {
                                    error_code = "MODEL_TOOL_CALL_INVALID".to_string();
                                    break;
                                }
                                let scope = crate::chat_tools::ToolScope {
                                    state: Some(state),
                                    pool,
                                    postgres: is_postgres(state),
                                    tenant_id,
                                    project_id: &thread.project_id,
                                    thread_id: &thread.id,
                                    user_id,
                                    execution_target: &thread.execution_target,
                                };
                                let result =
                                    crate::chat_tools::execute(&scope, name, &arguments).await;
                                let (ok, code) = match &result {
                                    Ok(_) => (true, Value::Null),
                                    Err((code, _)) => (false, json!(code)),
                                };
                                tool_log.push(json!({
                                    "name": name,
                                    "identifier": format!("platform.{}", name.trim_start_matches("stack_")),
                                    "kind": if name.starts_with("local_") { "local" } else { "platform" },
                                    "arguments": arguments,
                                    "ok": ok,
                                    "code": code,
                                }));
                                let payload = match result {
                                    Ok(value) => value,
                                    Err((code, message)) => {
                                        json!({"ok": false, "code": code, "message": message})
                                    }
                                };
                                let call_id = call.get("id").and_then(Value::as_str).unwrap_or("");
                                history.push(json!({
                                    "role": "tool",
                                    "tool_call_id": call_id,
                                    "content": serde_json::to_string(&payload).unwrap_or_else(|_| "{}".to_string()),
                                }));
                            }
                        }
                        if let Some(object) = usage.as_object_mut() {
                            object.insert("tools_offered".into(), json!(offered.len()));
                            object.insert("tool_calls".into(), json!(tool_log.len()));
                            object.insert("effort".into(), json!(thread.effort));
                            object
                                .insert("execution_target".into(), json!(thread.execution_target));
                        }
                    }
                }
            }
            Ok(None) => error_code = "MODEL_NOT_CONFIGURED".to_string(),
            Err(error) => return Err(error),
        },
    }
    let assistant_id = uuid::Uuid::new_v4().to_string();
    let assistant_now = Utc::now().to_rfc3339_opts(SecondsFormat::Micros, false);
    sqlx::query(sqlx::AssertSqlSafe(
        crate::sqldialect::chat_message_insert_with_error(is_postgres(state)),
    ))
    .bind(&assistant_id)
    .bind(&thread.id)
    .bind(&content)
    .bind(serde_json::to_string(&usage).unwrap_or_else(|_| "{}".to_string()))
    .bind(serde_json::to_string(&tool_log).unwrap_or_else(|_| "[]".to_string()))
    .bind(&error_code)
    .bind(&assistant_now)
    .execute(pool)
    .await
    .map_err(|error| error.to_string())?;
    sqlx::query(sqlx::AssertSqlSafe(crate::sqldialect::chat_thread_touch(
        is_postgres(state),
    )))
    .bind(&assistant_now)
    .bind(&thread.id)
    .execute(pool)
    .await
    .map_err(|error| error.to_string())?;
    Ok((thread.id, user_message_id, assistant_id, error_code))
}

#[cfg(test)]
mod gateway_tests {
    use super::*;

    fn model() -> ChatModel {
        ChatModel {
            id: "m".into(),
            provider_id: "p".into(),
            provider_name: "Example".into(),
            model_name: "model-1".into(),
            provider_type: "openai".into(),
            auth_mode: "platform_pool".into(),
            base_url: "https://example.com".into(),
            credential_ref: String::new(),
            config: json!({}),
            max_output_tokens: 1024,
            context_window: 8192,
            capabilities: vec!["chat".into()],
            fallback_model_id: None,
            enabled: true,
        }
    }

    #[test]
    fn provider_status_maps_to_legacy_codes() {
        assert_eq!(provider_http_error(&model(), 401, None).status(), 403);
        assert_eq!(provider_http_error(&model(), 404, None).status(), 502);
        assert_eq!(provider_http_error(&model(), 500, None).status(), 502);
    }

    #[test]
    fn model_endpoints_require_https_or_an_allowlisted_host() {
        assert!(model_endpoint_in_allowlist(
            "https://api.example.com/v1",
            "api.example.com",
            ""
        ));
        assert!(!model_endpoint_in_allowlist(
            "https://169.254.169.254/latest/meta-data",
            "",
            ""
        ));
        assert!(!model_endpoint_in_allowlist(
            "https://internal.example.com/v1",
            "api.example.com",
            ""
        ));
        assert!(model_endpoint_in_allowlist(
            "http://127.0.0.1:11434/v1",
            "",
            "127.0.0.1"
        ));
        assert!(!model_endpoint_in_allowlist(
            "http://169.254.169.254/latest/meta-data",
            "",
            ""
        ));
        assert!(!model_endpoint_in_allowlist("file:///etc/passwd", "", ""));
        assert!(!model_endpoint_in_allowlist("not a url", "", ""));
    }

    #[test]
    fn gateway_rejects_tools_without_the_capability() {
        let response =
            gateway_preflight(&model(), &[], &[json!({"type": "function"})]).unwrap_err();
        assert_eq!(response.status(), 502);
    }
}

#[cfg(test)]
mod provider_http_error_tests {
    use super::*;

    #[tokio::test]
    async fn provider_rate_limit_preserves_http_429_and_stable_error_code() {
        let model = ChatModel {
            id: "model-1".to_string(),
            provider_id: "provider-1".to_string(),
            provider_name: "Example provider".to_string(),
            model_name: "example-model".to_string(),
            provider_type: "openai_compatible".to_string(),
            auth_mode: "platform_pool".to_string(),
            base_url: "https://api.example.test/v1".to_string(),
            credential_ref: String::new(),
            config: json!({}),
            max_output_tokens: 1024,
            context_window: 8192,
            capabilities: vec!["chat".to_string()],
            fallback_model_id: None,
            enabled: true,
        };
        let response = provider_http_error(&model, 429, Some("rate limit exceeded".to_string()));
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);

        let body = axum::body::to_bytes(response.into_body(), 4096)
            .await
            .unwrap();
        let payload: Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(payload["error"]["code"], "MODEL_PROVIDER_RATE_LIMITED");
        assert!(payload["error"]["message"]
            .as_str()
            .unwrap()
            .contains("HTTP 429"));
    }
}

/// Live availability of all five execution boundaries for this project.
pub async fn execution_targets(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    let user = match require_user(&state, &headers).await {
        Ok(user) => user,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return unavailable();
    };
    match project_editor(pool, &tenant_id, &project_id, user.id).await {
        Ok(true) => {}
        Ok(false) => return forbidden(),
        Err(error) => return database_error(error),
    }
    Json(crate::execution_targets::catalog(&state, pool, &tenant_id, &project_id).await)
        .into_response()
}

#[cfg(test)]
mod multipart_tests {
    use super::multipart_file;

    #[test]
    fn an_empty_file_part_is_read_without_panicking() {
        let body = b"--cut\r\nContent-Disposition: form-data; name=\"file\"; filename=\"empty.txt\"\r\nContent-Type: text/plain\r\n\r\n--cut--\r\n";
        let part = multipart_file("multipart/form-data; boundary=cut", body)
            .expect("multipart parses")
            .expect("file part is present");
        assert_eq!(part.filename, "empty.txt");
        assert!(part.bytes.is_empty());
    }

    #[test]
    fn an_oversized_boundary_is_refused() {
        let boundary = "b".repeat(71);
        let content_type = format!("multipart/form-data; boundary={boundary}");
        assert!(multipart_file(&content_type, b"body").is_err());
    }

    #[test]
    fn a_file_part_keeps_its_body() {
        let body = b"--cut\r\nContent-Disposition: form-data; name=\"file\"; filename=\"note.txt\"\r\n\r\nhello\r\n--cut--\r\n";
        let part = multipart_file("multipart/form-data; boundary=cut", body)
            .expect("multipart parses")
            .expect("file part is present");
        assert_eq!(part.bytes, b"hello");
    }
}
