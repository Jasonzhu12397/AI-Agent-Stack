//! Manifest-driven HTTP connector operations.
//!
//! A Studio plugin publishes `manifest.http.operations[capability]` with a
//! method, a path, and the argument mappings for path, query and body. The
//! invocation must honour those mappings: posting the raw argument object at
//! the plugin endpoint reaches no real operation. This module renders the
//! request exactly as the platform connector did and maps upstream statuses
//! onto the stable capability fault codes.

use serde_json::{json, Map, Value};
use url::Url;

use crate::proxy::AppState;

#[derive(Debug)]
pub struct HttpFault {
    pub code: &'static str,
    pub message: String,
}

impl HttpFault {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

const MAX_INVOCATION_BODY_BYTES: usize = 512 * 1024;

const ALLOWED_METHODS: [&str; 5] = ["GET", "POST", "PUT", "PATCH", "DELETE"];

fn invocation_body_within_limit(body: &Value) -> bool {
    serde_json::to_vec(body)
        .map(|bytes| bytes.len() <= MAX_INVOCATION_BODY_BYTES)
        .unwrap_or(false)
}

fn form_pairs(body: &Value) -> Result<Vec<(String, String)>, HttpFault> {
    let Some(object) = body.as_object() else {
        return Err(HttpFault::new(
            "CAPABILITY_INVOCATION_FAILED",
            "Form connector bodies must be a flat object.",
        ));
    };
    let mut pairs = Vec::with_capacity(object.len());
    for (name, value) in object {
        let text = match value {
            Value::String(text) => text.clone(),
            Value::Number(number) => number.to_string(),
            Value::Bool(flag) => flag.to_string(),
            Value::Null => continue,
            Value::Array(_) | Value::Object(_) => {
                return Err(HttpFault::new(
                    "CAPABILITY_INVOCATION_FAILED",
                    "Form connector bodies accept scalar fields only.",
                ))
            }
        };
        pairs.push((name.clone(), text));
    }
    Ok(pairs)
}

enum MultipartPart {
    Text(String),
    File {
        filename: String,
        content_type: String,
        bytes: Vec<u8>,
    },
}

const MAX_MULTIPART_FILE_BYTES: usize = 384 * 1024;

fn multipart_file(value: &Map<String, Value>) -> Result<(String, String, Vec<u8>), HttpFault> {
    const ALLOWED: [&str; 3] = ["filename", "content_type", "base64"];
    if value.keys().any(|key| !ALLOWED.contains(&key.as_str())) {
        return Err(HttpFault::new(
            "CAPABILITY_INVOCATION_FAILED",
            "Multipart file objects accept only filename, content_type and base64.",
        ));
    }
    let filename = value
        .get("filename")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty() && name.len() <= 200)
        .filter(|name| !name.chars().any(char::is_control))
        .ok_or_else(|| {
            HttpFault::new(
                "CAPABILITY_INVOCATION_FAILED",
                "Multipart file objects need a filename of at most 200 bytes without control characters.",
            )
        })?;
    if filename.contains(['/', '\\']) {
        return Err(HttpFault::new(
            "CAPABILITY_INVOCATION_FAILED",
            "Multipart filenames must not contain a path separator.",
        ));
    }
    let content_type = value
        .get("content_type")
        .and_then(Value::as_str)
        .unwrap_or("application/octet-stream");
    if !content_type
        .chars()
        .all(|ch| ch.is_ascii_graphic() || ch == ' ')
        || content_type.contains(';')
    {
        return Err(HttpFault::new(
            "CAPABILITY_INVOCATION_FAILED",
            "Multipart content types must be a plain MIME type.",
        ));
    }
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(value.get("base64").and_then(Value::as_str).ok_or_else(|| {
            HttpFault::new(
                "CAPABILITY_INVOCATION_FAILED",
                "Multipart file objects need base64 content.",
            )
        })?)
        .map_err(|_| {
            HttpFault::new(
                "CAPABILITY_INVOCATION_FAILED",
                "Multipart file content is not valid base64.",
            )
        })?;
    if bytes.is_empty() {
        return Err(HttpFault::new(
            "CAPABILITY_INVOCATION_FAILED",
            "Multipart file content is empty.",
        ));
    }
    if bytes.len() > MAX_MULTIPART_FILE_BYTES {
        return Err(HttpFault::new(
            "CAPABILITY_BODY_TOO_LARGE",
            "A multipart file part exceeds 384 KiB.",
        ));
    }
    Ok((filename.to_string(), content_type.to_string(), bytes))
}

fn multipart_fields(body: &Value) -> Result<Vec<(String, MultipartPart)>, HttpFault> {
    let Some(object) = body.as_object() else {
        return Err(HttpFault::new(
            "CAPABILITY_INVOCATION_FAILED",
            "Multipart connector bodies must be a flat object.",
        ));
    };
    let mut fields = Vec::with_capacity(object.len());
    for (name, value) in object {
        let part =
            match value {
                Value::String(text) => MultipartPart::Text(text.clone()),
                Value::Number(number) => MultipartPart::Text(number.to_string()),
                Value::Bool(flag) => MultipartPart::Text(flag.to_string()),
                Value::Null => continue,
                Value::Object(object) => {
                    let (filename, content_type, bytes) = multipart_file(object)?;
                    MultipartPart::File {
                        filename,
                        content_type,
                        bytes,
                    }
                }
                Value::Array(_) => return Err(HttpFault::new(
                    "CAPABILITY_INVOCATION_FAILED",
                    "Multipart connector bodies accept text scalars and single file objects only.",
                )),
            };
        fields.push((name.clone(), part));
    }
    Ok(fields)
}

fn forbidden_header(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "authorization"
            | "proxy-authorization"
            | "cookie"
            | "set-cookie"
            | "host"
            | "content-length"
            | "transfer-encoding"
            | "connection"
            | "upgrade"
            | "te"
            | "trailer"
            | "expect"
            | "x-goog-api-key"
            | "x-api-key"
    )
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || "-_.!#$%&'*+^`|~".contains(ch))
}

fn valid_credential_header(name: &str, value: &str) -> bool {
    let normalized = name.to_ascii_lowercase();
    valid_header_name(name)
        && name.len() <= 128
        && !matches!(
            normalized.as_str(),
            "proxy-authorization"
                | "proxy-connection"
                | "cookie"
                | "set-cookie"
                | "host"
                | "content-length"
                | "transfer-encoding"
                | "connection"
                | "upgrade"
                | "te"
                | "trailer"
                | "expect"
        )
        && !value.is_empty()
        && value.len() <= 8192
        && !value.chars().any(char::is_control)
}

fn encode_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(*byte as char)
            }
            other => encoded.push_str(&format!("%{other:02X}")),
        }
    }
    encoded
}

fn mapped(operation: &Value, key: &str) -> Map<String, Value> {
    operation
        .get(key)
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default()
}

fn argument_text(value: &Value) -> Option<String> {
    match value {
        Value::String(text) => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn parse_credential(plain: &str) -> Result<Value, HttpFault> {
    serde_json::from_str::<Value>(plain).map_err(|_| {
        HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Connector credential has an invalid shape.",
        )
    })
}

fn vault_document_url(address: &str, path: &str) -> Result<Url, HttpFault> {
    if path.is_empty()
        || path.len() > 500
        || path.contains("..")
        || path.chars().any(char::is_whitespace)
        || !path
            .chars()
            .all(|value| value.is_ascii_alphanumeric() || "-_/.".contains(value))
    {
        return Err(HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Vault secret path is invalid.",
        ));
    }
    let base = Url::parse(address.trim_end_matches('/')).map_err(|_| {
        HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Credential resolver is not configured.",
        )
    })?;
    if !matches!(base.scheme(), "http" | "https")
        || base.host_str().is_none()
        || !base.username().is_empty()
        || base.password().is_some()
        || base.query().is_some()
        || base.fragment().is_some()
    {
        return Err(HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Credential resolver is not configured.",
        ));
    }
    let mut url = base;
    url.set_path(&format!("/v1/{}", path.trim_start_matches('/')));
    Ok(url)
}

/// Private connector endpoints are refused unless a developer explicitly opts
/// in. Never gate the egress guard on `cfg!(debug_assertions)`, because a debug
/// binary deployed by mistake would otherwise be an open SSRF proxy.
fn allow_private_plugin_endpoints() -> bool {
    std::env::var("AI_AGENT_STACK_ALLOW_PRIVATE_PLUGIN_ENDPOINTS")
        .is_ok_and(|value| matches!(value.trim(), "1" | "true" | "yes"))
}

/// Fetch a JSON credential from Vault KV v2 (`data.data`) or KV v1 (`data`).
/// Secrets never enter logs or error messages.
async fn fetch_vault_credential(tenant_id: &str, path: &str) -> Result<Value, HttpFault> {
    let address = std::env::var("VAULT_ADDR").map_err(|_| {
        HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Credential resolver is not configured.",
        )
    })?;
    let token = std::env::var("VAULT_TOKEN").map_err(|_| {
        HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Credential resolver token is not configured.",
        )
    })?;
    if tenant_id.is_empty()
        || !tenant_id
            .chars()
            .all(|value| value.is_ascii_alphanumeric() || "-_".contains(value))
    {
        return Err(HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Credential tenant scope is invalid.",
        ));
    }
    let scoped = format!("tenants/{tenant_id}/plugins/{path}");
    let url = vault_document_url(&address, &scoped)?;
    let client = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|_| {
            HttpFault::new(
                "CAPABILITY_AUTH_REQUIRED",
                "Credential resolver is unavailable.",
            )
        })?;
    let response = client
        .get(url)
        .header("X-Vault-Token", token)
        .send()
        .await
        .map_err(|_| {
            HttpFault::new(
                "CAPABILITY_AUTH_REQUIRED",
                "Credential resolver is unavailable.",
            )
        })?;
    if !response.status().is_success() {
        return Err(HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Credential resolver did not return the secret.",
        ));
    }
    let bytes = crate::plugin_host_guard::read_limited_bytes(response, 512 * 1024)
        .await
        .map_err(|_| {
            HttpFault::new(
                "CAPABILITY_AUTH_REQUIRED",
                "Credential resolver returned an invalid response.",
            )
        })?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|_| {
        HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Credential resolver returned an invalid response.",
        )
    })?;
    let data = body.get("data").ok_or_else(|| {
        HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Credential resolver did not return the secret.",
        )
    })?;
    let secret = data
        .get("data")
        .filter(|value| value.is_object())
        .or_else(|| data.is_object().then_some(data))
        .ok_or_else(|| {
            HttpFault::new(
                "CAPABILITY_AUTH_REQUIRED",
                "Credential resolver did not return the secret.",
            )
        })?;
    Ok(secret.clone())
}

/// Resolve a credential reference into request headers and an optional query
/// credential. OAuth contracts refresh before use so a connector never sends
/// an expired access token.
async fn resolve_auth(
    state: &AppState,
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    credential_ref: &str,
) -> Result<
    (
        Vec<(String, String)>,
        Option<(String, String)>,
        Option<String>,
    ),
    HttpFault,
> {
    if credential_ref.trim().is_empty() {
        return Err(HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Connector credential reference is missing.",
        ));
    }
    let (scheme, rest) = credential_ref.split_once("://").ok_or_else(|| {
        HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Connector credential reference is invalid.",
        )
    })?;
    let mut oauth_context: Option<(String, String)> = None;
    let credential = match scheme {
        "plugin" => {
            let Some(secret) = state.config.platform_secret_key.as_deref() else {
                return Err(HttpFault::new(
                    "CAPABILITY_AUTH_REQUIRED",
                    "Platform secret key is not configured.",
                ));
            };
            let sealed: Option<String> = sqlx::query_scalar(
                "SELECT sealed_value FROM core_agentplugincredential \
                 WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ? LIMIT 1",
            )
            .bind(rest)
            .bind(tenant_id)
            .fetch_optional(pool)
            .await
            .map_err(|_| {
                HttpFault::new(
                    "CAPABILITY_AUTH_REQUIRED",
                    "Connector credential could not be read.",
                )
            })?;
            let Some(sealed) = sealed else {
                return Err(HttpFault::new(
                    "CAPABILITY_AUTH_REQUIRED",
                    "Connector credential could not be resolved.",
                ));
            };
            let Some(plain) =
                crate::plugin_studio_api::open_scope(secret, "agent-plugin-credential", &sealed)
            else {
                return Err(HttpFault::new(
                    "CAPABILITY_AUTH_REQUIRED",
                    "Connector credential could not be decrypted.",
                ));
            };
            oauth_context = Some((rest.to_string(), sealed));
            parse_credential(&plain)?
        }
        "env" => {
            if !rest.starts_with("PLUGIN_SECRET_")
                || !rest.chars().all(|value| {
                    value.is_ascii_uppercase() || value.is_ascii_digit() || value == '_'
                })
            {
                return Err(HttpFault::new(
                    "CAPABILITY_AUTH_REQUIRED",
                    "Credential variable is outside the provider allowlist.",
                ));
            }
            let plain = std::env::var(rest).map_err(|_| {
                HttpFault::new(
                    "CAPABILITY_AUTH_REQUIRED",
                    "Credential variable is not available to the process.",
                )
            })?;
            parse_credential(&plain)?
        }
        "vault" => fetch_vault_credential(tenant_id, rest).await?,
        _ => {
            return Err(HttpFault::new(
                "CAPABILITY_AUTH_REQUIRED",
                "No credential provider is registered for this scheme.",
            ))
        }
    };
    let credential_type = credential.get("type").and_then(Value::as_str).unwrap_or("");
    match credential_type {
        "bearer" => {
            let token = credential
                .get("token")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty() && !value.contains('\n'))
                .ok_or_else(|| {
                    HttpFault::new(
                        "CAPABILITY_AUTH_REQUIRED",
                        "Connector bearer token is invalid.",
                    )
                })?;
            Ok((
                vec![("Authorization".into(), format!("Bearer {token}"))],
                None,
                None,
            ))
        }
        "header" => {
            let name = credential.get("name").and_then(Value::as_str).unwrap_or("");
            let value = credential
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or("");
            if !valid_credential_header(name, value) {
                return Err(HttpFault::new(
                    "CAPABILITY_AUTH_REQUIRED",
                    "Connector header credential is invalid.",
                ));
            }
            Ok((vec![(name.to_string(), value.to_string())], None, None))
        }
        "query" => {
            let name = credential.get("name").and_then(Value::as_str).unwrap_or("");
            let value = credential
                .get("value")
                .and_then(Value::as_str)
                .unwrap_or("");
            if name.is_empty() || value.is_empty() {
                return Err(HttpFault::new(
                    "CAPABILITY_AUTH_REQUIRED",
                    "Connector query credential is invalid.",
                ));
            }
            Ok((
                Vec::new(),
                Some((name.to_string(), value.to_string())),
                None,
            ))
        }
        "oauth2" => {
            let Some((id, sealed)) = oauth_context.as_ref() else {
                return Err(HttpFault::new(
                    "CAPABILITY_AUTH_REQUIRED",
                    "OAuth refresh requires a plugin credential contract.",
                ));
            };
            let Some(secret) = state.config.platform_secret_key.as_deref() else {
                return Err(HttpFault::new(
                    "CAPABILITY_AUTH_REQUIRED",
                    "Platform secret key is not configured.",
                ));
            };
            // A rotated refresh token is single-use. Serialise refresh per
            // credential, then re-read what the winner stored instead of
            // presenting the token it already replaced.
            let scope = format!("plugin-oauth-refresh:{tenant_id}:{id}");
            let lock = crate::oauth_refresh_lock::acquire(
                pool,
                crate::tenancy::is_postgres(state),
                &scope,
            )
            .await
            .map_err(|_| {
                HttpFault::new(
                    "CAPABILITY_OAUTH_REFRESH_BUSY",
                    "Another OAuth refresh holds this credential; retry shortly.",
                )
            })?;
            let mut sealed = sealed.clone();
            let mut contract = credential.clone();
            if let Ok(Some(current)) = sqlx::query_scalar::<_, String>(
                "SELECT sealed_value FROM core_agentplugincredential \
                 WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
            )
            .bind(id)
            .bind(tenant_id)
            .fetch_optional(pool)
            .await
            {
                if current != sealed {
                    if let Some(plain) = crate::plugin_studio_api::open_scope(
                        secret,
                        "agent-plugin-credential",
                        &current,
                    ) {
                        if let Ok(parsed) = serde_json::from_str::<Value>(&plain) {
                            sealed = current;
                            contract = parsed;
                        }
                    }
                }
            }
            let result = refresh_oauth(pool, tenant_id, id, secret, &sealed, contract).await;
            lock.release().await;
            let token = result?;
            Ok((
                vec![("Authorization".into(), format!("Bearer {token}"))],
                None,
                None,
            ))
        }
        _ => Err(HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Connector credential type is unsupported.",
        )),
    }
}

fn oauth_expires_in(body: &Value) -> Result<i64, HttpFault> {
    let Some(value) = body.get("expires_in") else {
        return Ok(3600);
    };
    let expires_in = value
        .as_i64()
        .filter(|seconds| (1..=31_536_000).contains(seconds));
    expires_in.ok_or_else(|| {
        HttpFault::new(
            "CAPABILITY_UPSTREAM_ERROR",
            "The token endpoint returned an invalid expiration interval.",
        )
    })
}

/// Refresh an OAuth contract when its access token is missing or about to
/// expire, and persist the renewed contract so the next call reuses it.
async fn refresh_oauth(
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    credential_id: &str,
    secret: &str,
    expected_sealed: &str,
    contract: Value,
) -> Result<String, HttpFault> {
    let access_token = contract
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let expires_at = contract
        .get("access_token_expires_at")
        .and_then(Value::as_str)
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok());
    let fresh = !access_token.is_empty()
        && expires_at
            .map(|stamp| stamp > chrono::Utc::now() + chrono::Duration::seconds(60))
            .unwrap_or(false);
    if fresh {
        return Ok(access_token);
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
        return Err(HttpFault::new(
            "CAPABILITY_AUTH_REQUIRED",
            "Connector OAuth contract is incomplete.",
        ));
    }
    let mut form = vec![
        ("grant_type".to_string(), "refresh_token".to_string()),
        ("client_id".to_string(), client_id.to_string()),
        ("refresh_token".to_string(), refresh_token.to_string()),
    ];
    if !client_secret.is_empty() {
        form.push(("client_secret".to_string(), client_secret.to_string()));
    }
    if let Some(scope) = contract.get("scope").and_then(Value::as_str) {
        if !scope.is_empty() {
            form.push(("scope".to_string(), scope.to_string()));
        }
    }
    let (host, addresses) = if allow_private_plugin_endpoints() {
        (String::new(), Vec::new())
    } else {
        crate::plugin_host_guard::validate_public_endpoint(token_url, "token_url")
            .await
            .map_err(|(code, message)| HttpFault::new(code, &message))?
    };
    let builder = if allow_private_plugin_endpoints() {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
    } else {
        crate::plugin_host_guard::pinned_client_builder(token_url, &addresses)
            .map_err(|error| HttpFault::new("CAPABILITY_UPSTREAM_ERROR", &error))?
            .timeout(std::time::Duration::from_secs(20))
    };
    let _ = host;
    let client = builder
        .build()
        .map_err(|error| HttpFault::new("CAPABILITY_UPSTREAM_ERROR", error.to_string()))?;
    let response = client
        .post(token_url)
        .form(&form)
        .send()
        .await
        .map_err(|_error| {
            HttpFault::new(
                "CAPABILITY_UPSTREAM_UNREACHABLE",
                "The token endpoint could not be reached.",
            )
        })?;
    let status = response.status();
    let body: Value = crate::plugin_host_guard::read_limited_bytes(response, 1024 * 1024)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| json!({}));
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(HttpFault::new(
            "CAPABILITY_UPSTREAM_AUTH_REJECTED",
            "The token endpoint rejected the refresh token.",
        ));
    }
    if !status.is_success() {
        return Err(HttpFault::new(
            "CAPABILITY_UPSTREAM_ERROR",
            "The token endpoint refused to refresh the credential.",
        ));
    }
    let new_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .filter(|token| !token.is_empty() && !token.chars().any(char::is_control))
        .ok_or_else(|| {
            HttpFault::new(
                "CAPABILITY_UPSTREAM_ERROR",
                "The token endpoint returned an invalid access token.",
            )
        })?;
    let expires_in = oauth_expires_in(&body)?;
    let mut updated = contract.clone();
    if let Some(object) = updated.as_object_mut() {
        object.insert("access_token".into(), json!(new_token));
        object.insert(
            "access_token_expires_at".into(),
            json!((chrono::Utc::now() + chrono::Duration::seconds(expires_in)).to_rfc3339()),
        );
        if let Some(refresh_token) = body
            .get("refresh_token")
            .and_then(Value::as_str)
            .filter(|token| !token.is_empty() && !token.chars().any(char::is_control))
        {
            object.insert("refresh_token".into(), json!(refresh_token));
        }
    }
    let contract_text = serde_json::to_string(&updated).map_err(|_| {
        HttpFault::new(
            "CAPABILITY_CREDENTIAL_PERSIST_FAILED",
            "The refreshed OAuth contract could not be serialized.",
        )
    })?;
    sealed_update(
        pool,
        tenant_id,
        credential_id,
        secret,
        expected_sealed,
        &contract_text,
    )
    .await?;
    Ok(new_token.to_string())
}

async fn sealed_update(
    pool: &sqlx::AnyPool,
    tenant_id: &str,
    credential_id: &str,
    secret: &str,
    expected_sealed: &str,
    plaintext: &str,
) -> Result<(), HttpFault> {
    let sealed = crate::plugin_studio_api::seal_scope(secret, "agent-plugin-credential", plaintext)
        .map_err(|_| {
            HttpFault::new(
                "CAPABILITY_CREDENTIAL_PERSIST_FAILED",
                "The refreshed OAuth contract could not be sealed.",
            )
        })?;
    let result = sqlx::query(
        "UPDATE core_agentplugincredential SET sealed_value = ? \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ? AND sealed_value = ?",
    )
    .bind(&sealed)
    .bind(credential_id)
    .bind(tenant_id)
    .bind(expected_sealed)
    .execute(pool)
    .await
    .map_err(|_| {
        HttpFault::new(
            "CAPABILITY_CREDENTIAL_PERSIST_FAILED",
            "The refreshed OAuth contract could not be stored.",
        )
    })?;
    if result.rows_affected() != 1 {
        return Err(HttpFault::new(
            "CAPABILITY_CREDENTIAL_PERSIST_FAILED",
            "The OAuth credential changed during refresh; retry with the latest credential state.",
        ));
    }
    Ok(())
}

/// How a connector authenticates: the tenant that owns the credential, the
/// installation's reference and whether the plugin requires one at all.
pub struct ConnectorAuth<'a> {
    pub state: &'a AppState,
    pub pool: &'a sqlx::AnyPool,
    pub tenant_id: &'a str,
    pub credential_ref: &'a str,
    pub auth_required: bool,
    /// The origin approved at installation time. A manifest may not redirect
    /// traffic to a different scheme, host or port after install.
    pub allowed_base_url: Option<&'a str>,
    /// Tenant plugin egress policy. Empty means no additional host restriction.
    pub egress_allowlist: Option<&'a [String]>,
}

impl ConnectorAuth<'_> {
    pub(crate) async fn resolve(
        &self,
    ) -> Result<
        (
            Vec<(String, String)>,
            Option<(String, String)>,
            Option<String>,
        ),
        HttpFault,
    > {
        resolve_auth(self.state, self.pool, self.tenant_id, self.credential_ref).await
    }
}

/// Match a lowercase host against exact entries and leading `*.` suffixes.
pub(crate) fn egress_host_allowed(host: &str, allowlist: &[String]) -> bool {
    allowlist
        .iter()
        .any(|entry| match entry.strip_prefix("*.") {
            Some(suffix) => host.len() > suffix.len() + 1 && host.ends_with(&format!(".{suffix}")),
            None => host == entry,
        })
}

/// Execute one operation from the plugin manifest.
fn endpoint_origin(value: &str) -> Option<(String, String, Option<u16>)> {
    let url = Url::parse(value).ok()?;
    Some((
        url.scheme().to_string(),
        url.host_str()?.to_ascii_lowercase(),
        url.port_or_known_default(),
    ))
}

pub async fn invoke_operation(
    auth: ConnectorAuth<'_>,
    manifest: &Value,
    capability: &str,
    arguments: &Value,
    timeout_seconds: i64,
) -> Result<Value, HttpFault> {
    let http = manifest
        .get("http")
        .ok_or_else(|| HttpFault::new("CAPABILITY_INVOCATION_FAILED", "Nothing to invoke."))?;
    let operation = http
        .get("operations")
        .and_then(|operations| operations.get(capability))
        .ok_or_else(|| {
            HttpFault::new(
                "CAPABILITY_INVOCATION_FAILED",
                "The plugin declares no operation for this capability.",
            )
        })?;
    let base_url = http
        .get("base_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let method = operation
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_ascii_uppercase();
    if !ALLOWED_METHODS.contains(&method.as_str()) || base_url.is_empty() {
        return Err(HttpFault::new(
            "CAPABILITY_INVOCATION_FAILED",
            "Connector HTTP method is not allowed.",
        ));
    }
    if let Some(allowed) = auth.allowed_base_url {
        let approved = endpoint_origin(allowed);
        let requested = endpoint_origin(&base_url);
        if approved.is_none() || requested.is_none() || approved != requested {
            return Err(HttpFault::new(
                "CAPABILITY_EGRESS_DENIED",
                "Connector operation targets an origin that was not approved at installation.",
            ));
        }
    }
    if let Some(allowlist) = auth.egress_allowlist {
        if !allowlist.is_empty() {
            let host = endpoint_origin(&base_url)
                .map(|(_, host, _)| host)
                .unwrap_or_default();
            if !egress_host_allowed(&host, allowlist) {
                return Err(HttpFault::new(
                    "CAPABILITY_EGRESS_DENIED",
                    "Connector operation targets a host outside the tenant egress policy.",
                ));
            }
        }
    }
    let path = operation.get("path").and_then(Value::as_str).unwrap_or("");
    if !path.starts_with('/')
        || path.starts_with("//")
        || path.contains('?')
        || path.contains('#')
        || path.contains("..")
    {
        return Err(HttpFault::new(
            "CAPABILITY_INVOCATION_FAILED",
            "Connector HTTP path is invalid.",
        ));
    }
    let body_param = operation.get("body_param").and_then(Value::as_str);
    let supplied = arguments.as_object().cloned().unwrap_or_default();
    let mut rendered = path.to_string();
    for (placeholder, argument) in mapped(operation, "path_params") {
        let name = argument.as_str().unwrap_or_default().to_string();
        let value = supplied.get(&name).and_then(argument_text).ok_or_else(|| {
            HttpFault::new(
                "CAPABILITY_INVOCATION_FAILED",
                "Connector HTTP argument mapping does not match its input schema.",
            )
        })?;
        rendered = rendered.replace(&format!("{{{placeholder}}}"), &encode_component(&value));
    }
    if rendered.contains('{') || rendered.contains('}') {
        return Err(HttpFault::new(
            "CAPABILITY_INVOCATION_FAILED",
            "Connector HTTP path contains an unresolved parameter.",
        ));
    }
    let mut query: Vec<(String, String)> = Vec::new();
    for (key, argument) in mapped(operation, "query_params") {
        let name = argument.as_str().unwrap_or_default().to_string();
        let Some(value) = supplied.get(&name) else {
            continue;
        };
        let values: Vec<&Value> = match value {
            Value::Array(items) => items.iter().collect(),
            other => vec![other],
        };
        for item in values {
            match item {
                Value::Null | Value::Bool(_) | Value::Object(_) | Value::Array(_) => {
                    return Err(HttpFault::new(
                        "CAPABILITY_INVOCATION_FAILED",
                        "Connector query parameters must be scalar values.",
                    ))
                }
                other => query.push((
                    key.clone(),
                    other
                        .as_str()
                        .map(str::to_string)
                        .unwrap_or_else(|| other.to_string()),
                )),
            }
        }
    }
    let mut headers: Vec<(String, String)> = vec![("Accept".into(), "application/json".into())];
    for (name, value) in mapped(operation, "headers") {
        let Some(text) = value
            .as_str()
            .filter(|text| !text.is_empty() && !text.contains('\n'))
        else {
            return Err(HttpFault::new(
                "CAPABILITY_INVOCATION_FAILED",
                "Connector operation contains an unsafe static header.",
            ));
        };
        if forbidden_header(&name) || !valid_header_name(&name) {
            return Err(HttpFault::new(
                "CAPABILITY_INVOCATION_FAILED",
                "Connector operation contains an unsafe static header.",
            ));
        }
        headers.push((name, text.to_string()));
    }
    if auth.auth_required {
        let (auth_headers, query_credential, _) = auth.resolve().await?;
        let auth_required_name = operation
            .get("auth_query_parameter")
            .and_then(Value::as_str)
            .map(str::to_string);
        match query_credential {
            Some((name, value)) => {
                if auth_required_name.as_deref() != Some(name.as_str()) {
                    return Err(HttpFault::new(
                        "CAPABILITY_INVOCATION_FAILED",
                        "Connector query credential does not match the operation configuration.",
                    ));
                }
                query.push((name, value));
            }
            None => {
                if auth_required_name.is_some() {
                    return Err(HttpFault::new(
                        "CAPABILITY_INVOCATION_FAILED",
                        "Connector operation requires a query credential.",
                    ));
                }
                headers.extend(auth_headers);
            }
        }
    }
    let body = body_param.and_then(|name| supplied.get(name)).cloned();
    if let Some(body) = body.as_ref() {
        if !invocation_body_within_limit(body) {
            return Err(HttpFault::new(
                "CAPABILITY_BODY_TOO_LARGE",
                "Connector request body exceeds the 512 KiB limit.",
            ));
        }
    }
    if method == "GET" && body.is_some() {
        return Err(HttpFault::new(
            "CAPABILITY_INVOCATION_FAILED",
            "GET connector operations cannot send a request body.",
        ));
    }
    let url = format!("{}{rendered}", base_url.trim_end_matches('/'));
    let parsed = url::Url::parse(&url)
        .map_err(|_| HttpFault::new("CAPABILITY_INVOCATION_FAILED", "Connector URL is invalid."))?;
    // Never skip the public-host guard based on the build profile. Local
    // development with loopback connectors requires an explicit opt-in.
    let (host, addresses) = if allow_private_plugin_endpoints() {
        (
            parsed.host_str().unwrap_or_default().to_string(),
            Vec::new(),
        )
    } else {
        crate::plugin_host_guard::validate_public_endpoint(&url, "base_url")
            .await
            .map_err(|(code, message)| HttpFault::new(code, &message))?
    };
    let builder = if allow_private_plugin_endpoints() {
        reqwest::Client::builder()
            .timeout(std::time::Duration::from_secs(
                timeout_seconds.clamp(1, 300) as u64,
            ))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
    } else {
        crate::plugin_host_guard::pinned_client_builder(&url, &addresses)
            .map_err(|error| HttpFault::new("CAPABILITY_UPSTREAM_ERROR", &error))?
            .timeout(std::time::Duration::from_secs(
                timeout_seconds.clamp(1, 300) as u64,
            ))
    };
    let client = builder
        .build()
        .map_err(|error| HttpFault::new("CAPABILITY_UPSTREAM_ERROR", error.to_string()))?;
    let _ = host;
    let mut request = client.request(
        reqwest::Method::from_bytes(method.as_bytes()).map_err(|_| {
            HttpFault::new(
                "CAPABILITY_INVOCATION_FAILED",
                "Connector HTTP method is not allowed.",
            )
        })?,
        &url,
    );
    for (name, value) in &headers {
        request = request.header(name, value);
    }
    if !query.is_empty() {
        request = request.query(&query);
    }
    if let Some(body) = body {
        if operation.get("body_encoding").and_then(Value::as_str) == Some("form") {
            let pairs = form_pairs(&body)?;
            request = request.form(&pairs);
        } else if operation.get("body_encoding").and_then(Value::as_str) == Some("multipart") {
            let fields = multipart_fields(&body)?;
            let mut form = reqwest::multipart::Form::new();
            for (name, part) in fields {
                form = match part {
                    MultipartPart::Text(text) => form.text(name, text),
                    MultipartPart::File {
                        filename,
                        content_type,
                        bytes,
                    } => form.part(
                        name,
                        reqwest::multipart::Part::bytes(bytes)
                            .file_name(filename)
                            .mime_str(&content_type)
                            .map_err(|_| {
                                HttpFault::new(
                                    "CAPABILITY_INVOCATION_FAILED",
                                    "Multipart content type is invalid.",
                                )
                            })?,
                    ),
                };
            }
            request = request.multipart(form);
        } else {
            request = request.json(&body);
        }
    }
    let started = std::time::Instant::now();
    let response = request.send().await.map_err(|error| {
        if error.is_timeout() {
            HttpFault::new("CAPABILITY_TIMEOUT", "Connector HTTP request timed out.")
        } else {
            HttpFault::new(
                "CAPABILITY_UPSTREAM_UNREACHABLE",
                "Connector endpoint is unreachable.",
            )
        }
    })?;
    let status = response.status();
    let _ = started;
    if status.is_redirection() {
        return Err(HttpFault::new(
            "CAPABILITY_UPSTREAM_UNREACHABLE",
            "Connector redirects are not allowed.",
        ));
    }
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(HttpFault::new(
            "CAPABILITY_UPSTREAM_AUTH_REJECTED",
            "Connector rejected the configured credential.",
        ));
    }
    if status.is_client_error() {
        return Err(HttpFault::new(
            "CAPABILITY_UPSTREAM_CLIENT_ERROR",
            "Connector returned a 4xx status.",
        ));
    }
    if status.is_server_error() {
        return Err(HttpFault::new(
            "CAPABILITY_UPSTREAM_SERVER_ERROR",
            "Connector returned a 5xx status.",
        ));
    }
    let content_type = response
        .headers()
        .get("content-type")
        .and_then(|value| value.to_str().ok())
        .unwrap_or("")
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    if content_type != "application/json" && !content_type.ends_with("+json") {
        return Err(HttpFault::new(
            "CAPABILITY_UPSTREAM_INVALID_RESPONSE",
            "Connector response content type must be JSON.",
        ));
    }
    let bytes = crate::plugin_host_guard::read_limited_bytes(response, 1_048_576)
        .await
        .map_err(|error| {
            HttpFault::new(
                "CAPABILITY_UPSTREAM_INVALID_RESPONSE",
                format!("Connector response rejected: {error}"),
            )
        })?;
    let result: Value = serde_json::from_slice(&bytes).map_err(|_| {
        HttpFault::new(
            "CAPABILITY_UPSTREAM_INVALID_RESPONSE",
            "Connector response must be a UTF-8 JSON document.",
        )
    })?;
    if !result.is_object() {
        return Err(HttpFault::new(
            "CAPABILITY_UPSTREAM_INVALID_RESPONSE",
            "Connector response must be a JSON object.",
        ));
    }
    Ok(result)
}

/// Whether a plugin manifest carries per-capability HTTP operations.
pub fn has_operations(manifest: &Value) -> bool {
    manifest
        .get("http")
        .and_then(|http| http.get("operations"))
        .and_then(Value::as_object)
        .map(|operations| !operations.is_empty())
        .unwrap_or(false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manifest_without_operations_is_not_operation_driven() {
        assert!(!has_operations(
            &json!({"http": {"base_url": "https://example.com"}})
        ));
        assert!(has_operations(&json!({
            "http": {"operations": {"ping": {"method": "GET", "path": "/ping"}}}
        })));
    }

    #[test]
    fn oauth_expiration_defaults_and_rejects_invalid_intervals() {
        assert_eq!(oauth_expires_in(&json!({})).unwrap(), 3600);
        assert_eq!(
            oauth_expires_in(&json!({"expires_in": 7200})).unwrap(),
            7200
        );
        assert!(oauth_expires_in(&json!({"expires_in": 0})).is_err());
        assert!(oauth_expires_in(&json!({"expires_in": -1})).is_err());
        assert!(oauth_expires_in(&json!({"expires_in": 31_536_001})).is_err());
        assert!(oauth_expires_in(&json!({"expires_in": "3600"})).is_err());
    }

    #[test]
    fn credential_headers_reject_transport_and_cookie_headers() {
        assert!(valid_credential_header("X-API-Key", "secret"));
        assert!(valid_credential_header("Authorization", "Bearer secret"));
        assert!(!valid_credential_header("Host", "internal.example"));
        assert!(!valid_credential_header("Cookie", "session=secret"));
        assert!(!valid_credential_header("Content-Length", "0"));
        assert!(!valid_credential_header(
            "X-API-Key",
            "secret\r\nHost: internal"
        ));
        assert!(!valid_credential_header("X-API-Key", ""));
        assert!(!valid_credential_header("X-API-Key", &"x".repeat(8193)));
    }

    #[test]
    fn path_components_are_escaped() {
        assert_eq!(encode_component("a/b c"), "a%2Fb%20c");
    }

    #[test]
    fn tenant_egress_policy_matches_exact_and_wildcard_hosts() {
        let allow = vec![
            "api.example.com".to_string(),
            "*.tools.example.com".to_string(),
        ];
        assert!(egress_host_allowed("api.example.com", &allow));
        assert!(!egress_host_allowed("evil.example.com", &allow));
        assert!(egress_host_allowed("runner.tools.example.com", &allow));
        assert!(!egress_host_allowed("tools.example.com", &allow));
        assert!(!egress_host_allowed(
            "x.tools.example.com.attacker.com",
            &allow
        ));
        assert!(!egress_host_allowed("anything.example.com", &[]));
    }
}

#[cfg(test)]
mod credential_tests {
    use super::*;

    #[test]
    fn vault_url_only_builds_safe_absolute_secret_paths() {
        let url = vault_document_url("https://vault.example.com", "kv/data/plugins/api").unwrap();
        assert_eq!(
            url.as_str(),
            "https://vault.example.com/v1/kv/data/plugins/api"
        );
        assert!(vault_document_url("https://vault.example.com", "../sys/seal").is_err());
        assert!(vault_document_url("file:///etc/passwd", "kv/data/x").is_err());
        assert!(vault_document_url("https://user:pass@vault.example.com", "kv/data/x").is_err());
        assert!(vault_document_url("https://vault.example.com?x=1", "kv/data/x").is_err());
        assert!(vault_document_url("https://vault.example.com", "").is_err());
    }

    #[test]
    fn credential_payloads_must_be_json_objects_or_values() {
        assert_eq!(
            parse_credential(r#"{"type":"bearer","token":"t"}"#).unwrap()["type"],
            "bearer"
        );
        assert!(parse_credential("plain-token").is_err());
        assert!(parse_credential("").is_err());
    }

    #[test]
    fn form_bodies_flatten_scalars_and_reject_nesting() {
        let body = serde_json::json!({"user": "ada", "age": 36, "active": true, "skip": null});
        let pairs = form_pairs(&body).unwrap();
        assert_eq!(
            pairs,
            vec![
                ("active".to_string(), "true".to_string()),
                ("age".to_string(), "36".to_string()),
                ("user".to_string(), "ada".to_string()),
            ]
        );
        assert!(form_pairs(&serde_json::json!({"nested": {"a": 1}})).is_err());
        assert!(form_pairs(&serde_json::json!(["a"])).is_err());
    }

    #[test]
    fn multipart_bodies_accept_text_and_single_file_parts() {
        use base64::Engine;
        let body = serde_json::json!({
            "title": "Q4", "count": 3, "draft": false, "skip": null,
            "upload": {
                "filename": "report.txt",
                "content_type": "text/plain",
                "base64": base64::engine::general_purpose::STANDARD.encode(b"hello")
            }
        });
        let fields = multipart_fields(&body).unwrap();
        assert_eq!(fields.len(), 4);
        assert!(matches!(&fields[0].1, MultipartPart::Text(text) if text == "3"));
        assert!(matches!(&fields[1].1, MultipartPart::Text(text) if text == "false"));
        assert!(matches!(&fields[2].1, MultipartPart::Text(text) if text == "Q4"));
        match &fields[3].1 {
            MultipartPart::File {
                filename,
                content_type,
                bytes,
                ..
            } => {
                assert_eq!(filename, "report.txt");
                assert_eq!(content_type, "text/plain");
                assert_eq!(bytes, b"hello");
            }
            MultipartPart::Text(_) => panic!("expected a file part"),
        }
        assert!(multipart_fields(&serde_json::json!({"file": {"base64": "AA=="}})).is_err());
        assert!(
            multipart_fields(&serde_json::json!({"file": {"filename": "x", "base64": "%%%"}}))
                .is_err()
        );
        assert!(multipart_fields(
            &serde_json::json!({"file": {"filename": "../x", "base64": "AA=="}})
        )
        .is_err());
        assert!(multipart_fields(&serde_json::json!({"file": {"filename": "x", "content_type": "text/plain; charset=utf-8", "base64": "AA=="}})).is_err());
        assert!(multipart_fields(&serde_json::json!(["a"])).is_err());
    }

    #[test]
    fn invocation_bodies_cap_at_half_a_megabyte() {
        assert!(invocation_body_within_limit(
            &serde_json::json!({"text": "ok"})
        ));
        let oversized = serde_json::json!({"text": "x".repeat(600 * 1024)});
        assert!(!invocation_body_within_limit(&oversized));
    }
}
