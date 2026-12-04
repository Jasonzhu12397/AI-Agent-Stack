#![allow(clippy::result_large_err)]

//! OAuth connection state for installed plugins.
//!
//! A plugin installation holds a `plugin://<credential>` reference. When that
//! credential was produced by the authorization-code flow it contains a sealed
//! OAuth contract, which is the only trustworthy source for token endpoint,
//! scopes and expiry. This module reads that contract, refreshes it in place,
//! and disconnects it locally; it never invents a provider or an expiry.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Value};
use sqlx::{AnyPool, Row};

use crate::proxy::AppState;

fn now_sql(state: &AppState) -> &'static str {
    if state
        .config
        .database_url
        .as_deref()
        .unwrap_or("")
        .starts_with("postgres")
    {
        "NOW()"
    } else {
        "datetime('now')"
    }
}

async fn require_project(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    project_id: &str,
) -> Result<AnyPool, Response> {
    let user = crate::billing_api::require_user(state, headers).await?;
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": "Database is unavailable."})),
        )
            .into_response());
    };
    match crate::tenancy::project_access(pool, tenant_id, project_id, user.id).await {
        Ok(true) => Ok(pool.clone()),
        Ok(false) => Err((
            StatusCode::NOT_FOUND,
            Json(json!({"detail": "Project not found."})),
        )
            .into_response()),
        Err(error) => Err((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": error.to_string()})),
        )
            .into_response()),
    }
}

fn contract_status(contract: &Value) -> (&'static str, Option<String>) {
    let expires_at = contract
        .get("access_token_expires_at")
        .and_then(Value::as_str)
        .map(str::to_string);
    let expired = expires_at
        .as_deref()
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
        .map(|value| value < chrono::Utc::now())
        .unwrap_or(false);
    let has_refresh = contract
        .get("refresh_token")
        .and_then(Value::as_str)
        .map(|value| !value.is_empty())
        .unwrap_or(false);
    if expired {
        ("EXPIRED", expires_at)
    } else if has_refresh || contract.get("access_token").is_some() {
        ("CONNECTED", expires_at)
    } else {
        ("NEEDS_AUTH", expires_at)
    }
}

/// `GET /api/v1/tenants/{t}/projects/{p}/plugin-oauth/`
pub async fn list_connections(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id)): Path<(String, String)>,
) -> Response {
    let pool = match require_project(&state, &headers, &tenant_id, &project_id).await {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let sql =
        "SELECT CAST(i.id AS TEXT) AS installation_id, CAST(i.plugin_id AS TEXT) AS plugin_id, \
               i.credential_ref, d.name, d.plugin_key, d.endpoint_url \
               FROM core_agentplugininstallation i \
               JOIN core_agentplugindefinition d ON d.id = i.plugin_id \
               WHERE CAST(i.tenant_id AS TEXT) = ? AND CAST(i.project_id AS TEXT) = ? \
               ORDER BY d.name";
    let rows = match sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
        .bind(&tenant_id)
        .bind(&project_id)
        .fetch_all(&pool)
        .await
    {
        Ok(rows) => rows,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": error.to_string()})),
            )
                .into_response()
        }
    };
    let Some(secret) = state.config.platform_secret_key.as_deref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": "Platform secret key is not configured."})),
        )
            .into_response();
    };
    let mut connections = Vec::new();
    for row in rows {
        let installation_id = row
            .try_get::<String, _>("installation_id")
            .unwrap_or_default();
        let plugin_id = row.try_get::<String, _>("plugin_id").unwrap_or_default();
        let name = row.try_get::<String, _>("name").unwrap_or_default();
        let plugin_key = row.try_get::<String, _>("plugin_key").unwrap_or_default();
        let endpoint_url = row.try_get::<String, _>("endpoint_url").unwrap_or_default();
        let credential_ref = row
            .try_get::<String, _>("credential_ref")
            .unwrap_or_default();
        let credential_id = credential_ref.strip_prefix("plugin://").unwrap_or("");
        let mut entry = json!({
            "installation_id": installation_id,
            "plugin_id": plugin_id,
            "plugin_key": plugin_key,
            "name": name,
            "endpoint_url": endpoint_url,
            "status": "UNCONFIGURED",
            "granted_scopes": [],
            "has_refresh_token": false,
            "expires_at": null,
            "token_url": null,
            "client_id": null,
            "callback_path": "/integrations",
        });
        if !credential_id.is_empty() {
            let sql = "SELECT sealed_value FROM core_agentplugincredential \
                       WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?";
            if let Ok(Some(credential)) = sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
                .bind(credential_id)
                .bind(&tenant_id)
                .fetch_optional(&pool)
                .await
            {
                let sealed = credential
                    .try_get::<String, _>("sealed_value")
                    .unwrap_or_default();
                if let Some(plaintext) =
                    crate::plugin_studio_api::open_scope(secret, "agent-plugin-credential", &sealed)
                {
                    if let Ok(contract) = serde_json::from_str::<Value>(&plaintext) {
                        if contract.get("type").and_then(Value::as_str) == Some("oauth2") {
                            let (status, expires_at) = contract_status(&contract);
                            let scopes = contract
                                .get("scope")
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .split_whitespace()
                                .map(str::to_string)
                                .collect::<Vec<_>>();
                            entry["status"] = json!(status);
                            entry["expires_at"] = json!(expires_at);
                            entry["token_url"] =
                                contract.get("token_url").cloned().unwrap_or(Value::Null);
                            entry["client_id"] =
                                contract.get("client_id").cloned().unwrap_or(Value::Null);
                            entry["has_refresh_token"] = json!(contract
                                .get("refresh_token")
                                .and_then(Value::as_str)
                                .map(|value| !value.is_empty())
                                .unwrap_or(false));
                            entry["granted_scopes"] = json!(scopes);
                            entry["credential_id"] = json!(credential_id);
                            entry["redirect_uri"] =
                                contract.get("redirect_uri").cloned().unwrap_or(Value::Null);
                        }
                    }
                }
            }
        }
        connections.push(entry);
    }
    Json(json!({"count": connections.len(), "connections": connections})).into_response()
}

async fn installation_credential(
    pool: &AnyPool,
    tenant_id: &str,
    installation_id: &str,
) -> Result<(String, String), Response> {
    let sql = "SELECT CAST(i.credential_ref AS TEXT) AS credential_ref, d.name \
               FROM core_agentplugininstallation i \
               JOIN core_agentplugindefinition d ON d.id = i.plugin_id \
               WHERE CAST(i.id AS TEXT) = ? AND CAST(i.tenant_id AS TEXT) = ?";
    let row = sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
        .bind(installation_id)
        .bind(tenant_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": error.to_string()})),
            )
                .into_response()
        })?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({"detail": "Installation not found."})),
            )
                .into_response()
        })?;
    let credential_ref = row
        .try_get::<String, _>("credential_ref")
        .unwrap_or_default();
    let credential_id = credential_ref
        .strip_prefix("plugin://")
        .unwrap_or("")
        .to_string();
    if credential_id.is_empty() {
        return Err((
            StatusCode::CONFLICT,
            Json(json!({"detail": "This installation has no OAuth credential."})),
        )
            .into_response());
    }
    Ok((
        credential_id,
        row.try_get::<String, _>("name").unwrap_or_default(),
    ))
}

async fn read_contract(
    state: &AppState,
    tenant_id: &str,
    credential_id: &str,
) -> Result<(Value, String), Response> {
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": "Database is unavailable."})),
        )
            .into_response());
    };
    let Some(secret) = state.config.platform_secret_key.as_deref() else {
        return Err((
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": "Platform secret key is not configured."})),
        )
            .into_response());
    };
    let sql = "SELECT sealed_value FROM core_agentplugincredential \
               WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?";
    let row = sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
        .bind(credential_id)
        .bind(tenant_id)
        .fetch_optional(pool)
        .await
        .map_err(|error| {
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": error.to_string()})),
            )
                .into_response()
        })?
        .ok_or_else(|| {
            (
                StatusCode::NOT_FOUND,
                Json(json!({"detail": "Credential not found."})),
            )
                .into_response()
        })?;
    let sealed = row.try_get::<String, _>("sealed_value").unwrap_or_default();
    let plaintext =
        crate::plugin_studio_api::open_scope(secret, "agent-plugin-credential", &sealed)
            .ok_or_else(|| {
                (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"detail": "The credential could not be opened."})),
                )
                    .into_response()
            })?;
    let contract = serde_json::from_str::<Value>(&plaintext).map_err(|_| {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": "The credential is not an OAuth contract."})),
        )
            .into_response()
    })?;
    Ok((contract, sealed))
}

/// A stored access token with more than a minute left is reused instead of
/// rotated. Concurrent callers that queued behind the lock land here after the
/// winner has written the new token, so they do not burn a second refresh.
fn access_token_is_fresh(contract: &Value, now: chrono::DateTime<chrono::Utc>) -> bool {
    contract
        .get("access_token")
        .and_then(Value::as_str)
        .is_some_and(|value| !value.is_empty())
        && contract
            .get("access_token_expires_at")
            .and_then(Value::as_str)
            .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
            .is_some_and(|expires_at| expires_at > now + chrono::Duration::seconds(60))
}

/// `POST /api/v1/tenants/{t}/projects/{p}/plugin-oauth/{installation_id}/refresh/`
pub async fn refresh_connection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, installation_id)): Path<(String, String, String)>,
) -> Response {
    let pool = match require_project(&state, &headers, &tenant_id, &project_id).await {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let (credential_id, _name) =
        match installation_credential(&pool, &tenant_id, &installation_id).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    // Rotation makes concurrent refreshes destructive: the second call would
    // present the token the first call just replaced. Serialise per credential
    // across replicas before reading or exchanging anything.
    let scope = format!("plugin-oauth-refresh:{tenant_id}:{credential_id}");
    let lock = match crate::oauth_refresh_lock::acquire(
        &pool,
        crate::tenancy::is_postgres(&state),
        &scope,
    )
    .await
    {
        Ok(lock) => lock,
        Err(error) => {
            return (
                StatusCode::CONFLICT,
                Json(json!({"detail": error, "code": "OAUTH_REFRESH_BUSY"})),
            )
                .into_response()
        }
    };
    let result = refresh_credential(&state, &pool, &tenant_id, &credential_id).await;
    lock.release().await;
    result
}

async fn refresh_credential(
    state: &AppState,
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    credential_id: &str,
) -> Response {
    let (contract, _sealed) = match read_contract(state, &tenant_id, &credential_id).await {
        Ok(value) => value,
        Err(response) => return response,
    };

    if access_token_is_fresh(&contract, chrono::Utc::now()) {
        return Json(json!({"status": "CONNECTED", "reused": true})).into_response();
    }
    let token_url = contract
        .get("token_url")
        .and_then(Value::as_str)
        .unwrap_or("");
    let client_id = contract
        .get("client_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let client_secret = contract
        .get("client_secret")
        .and_then(Value::as_str)
        .unwrap_or("");
    let refresh_token = contract
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or("");
    if token_url.is_empty() || client_id.is_empty() || refresh_token.is_empty() {
        return (
            StatusCode::CONFLICT,
            Json(json!({"detail": "The stored contract has no token URL, client id or refresh token."})),
        )
            .into_response();
    }
    let (token_url, addresses) =
        match crate::plugin_host_guard::validate_public_endpoint(token_url, "token_url").await {
            Ok(endpoint) => endpoint,
            Err((code, message)) => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(json!({"detail": message, "code": code})),
                )
                    .into_response()
            }
        };
    let client = match crate::plugin_host_guard::pinned_client_builder(&token_url, &addresses)
        .and_then(|builder| {
            builder
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .map_err(|error| error.to_string())
        }) {
        Ok(client) => client,
        Err(error) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"detail": error})),
            )
                .into_response()
        }
    };
    let response =
        match client
            .post(&token_url)
            .form(&[
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh_token),
                ("client_id", client_id),
                ("client_secret", client_secret),
            ])
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => return (
                StatusCode::BAD_GATEWAY,
                Json(
                    json!({"detail": format!("The token endpoint could not be reached: {error}")}),
                ),
            )
                .into_response(),
        };
    let status = response.status();
    let body: Value = crate::plugin_host_guard::read_limited_bytes(response, 1024 * 1024)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| json!({}));
    if !status.is_success() {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"detail": "The token endpoint rejected the refresh token."})),
        )
            .into_response();
    }
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("");
    if access_token.is_empty() {
        return (
            StatusCode::BAD_GATEWAY,
            Json(json!({"detail": "The token endpoint returned no access token."})),
        )
            .into_response();
    }
    let expires_in = body
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(3600);
    let refresh_token = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or(refresh_token);
    let mut updated = contract.clone();
    updated["access_token"] = json!(access_token);
    updated["refresh_token"] = json!(refresh_token);
    updated["access_token_expires_at"] =
        json!((chrono::Utc::now() + chrono::Duration::seconds(expires_in)).to_rfc3339());
    let Some(secret) = state.config.platform_secret_key.as_deref() else {
        return (
            StatusCode::SERVICE_UNAVAILABLE,
            Json(json!({"detail": "Platform secret key is not configured."})),
        )
            .into_response();
    };
    let sealed = match crate::plugin_studio_api::seal_scope(
        secret,
        "agent-plugin-credential",
        &serde_json::to_string(&updated).unwrap_or_default(),
    ) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let sql = "UPDATE core_agentplugincredential SET sealed_value = ? \
               WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?";
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(sql.to_string()))
        .bind(&sealed)
        .bind(credential_id)
        .bind(tenant_id)
        .execute(pool)
        .await
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": error.to_string()})),
        )
            .into_response();
    }
    Json(json!({"status": "CONNECTED", "expires_in": expires_in})).into_response()
}

/// `POST /api/v1/tenants/{t}/projects/{p}/plugin-oauth/{installation_id}/disconnect/`
pub async fn disconnect_connection(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, project_id, installation_id)): Path<(String, String, String)>,
) -> Response {
    let pool = match require_project(&state, &headers, &tenant_id, &project_id).await {
        Ok(pool) => pool,
        Err(response) => return response,
    };
    let (credential_id, _name) =
        match installation_credential(&pool, &tenant_id, &installation_id).await {
            Ok(value) => value,
            Err(response) => return response,
        };
    let now = now_sql(&state);
    let detach = format!(
        "UPDATE core_agentplugininstallation SET credential_ref = '', updated_at = {now} \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?"
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(detach))
        .bind(&installation_id)
        .bind(&tenant_id)
        .execute(&pool)
        .await
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": error.to_string()})),
        )
            .into_response();
    }
    let delete = "DELETE FROM core_agentplugincredential WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?";
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe(delete.to_string()))
        .bind(&credential_id)
        .bind(&tenant_id)
        .execute(&pool)
        .await
    {
        return (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({"detail": error.to_string()})),
        )
            .into_response();
    }
    Json(json!({"status": "UNCONFIGURED"})).into_response()
}

#[cfg(test)]
mod refresh_tests {
    use super::access_token_is_fresh;
    use serde_json::json;

    #[test]
    fn only_tokens_with_a_minute_left_are_reused() {
        let now = chrono::Utc::now();
        let contract = json!({
            "access_token": "live",
            "access_token_expires_at": (now + chrono::Duration::seconds(120)).to_rfc3339(),
        });
        assert!(access_token_is_fresh(&contract, now));
        let expiring = json!({
            "access_token": "live",
            "access_token_expires_at": (now + chrono::Duration::seconds(30)).to_rfc3339(),
        });
        assert!(!access_token_is_fresh(&expiring, now));
        assert!(!access_token_is_fresh(
            &json!({"access_token": "live"}),
            now
        ));
        assert!(!access_token_is_fresh(&json!({"access_token": ""}), now));
    }
}
