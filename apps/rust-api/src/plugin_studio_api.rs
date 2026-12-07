#![allow(clippy::result_large_err)]
//! Native Plugin Studio discovery, publish and connection test endpoints.

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use base64::Engine as _;
use serde_json::{json, Map, Value};
use sqlx::Row;

use crate::billing_api::{require_user, tenant_admin, tenant_member};
use crate::proxy::AppState;

const MAX_TOOLS: usize = 32;
const MAX_DISCOVERY_RESPONSE_BYTES: usize = 2 * 1024 * 1024;

fn studio_error(status: StatusCode, code: &str, message: &str) -> Response {
    (
        status,
        Json(json!({"error": {"code": code, "message": message, "details": {}}})),
    )
        .into_response()
}

fn database_error(message: String) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        Json(json!({"error": {"code": "DATABASE_UNAVAILABLE", "message": message}})),
    )
        .into_response()
}

fn safe_name(raw: &str) -> Option<String> {
    let mut cleaned = String::new();
    for ch in raw.chars() {
        if ch.is_ascii_alphanumeric() {
            cleaned.push(ch.to_ascii_lowercase());
        } else if matches!(ch, '_' | '-') {
            cleaned.push('_');
        }
    }
    let trimmed = cleaned.trim_matches('_');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.chars().take(64).collect())
    }
}

fn text_output_schema() -> Value {
    json!({"type": "object", "properties": {"text": {"type": "string", "maxLength": 65536}}, "required": ["text"], "additionalProperties": false})
}

fn parameter_schema(raw: &Value, location: &str) -> Value {
    let mut schema = raw
        .get("schema")
        .cloned()
        .unwrap_or_else(|| json!({"type": "string"}));
    let kind = schema
        .get("type")
        .and_then(Value::as_str)
        .unwrap_or("string");
    if matches!(location, "path" | "query") && !matches!(kind, "string" | "integer") {
        schema = json!({"type": "string", "maxLength": 65536});
    }
    schema
}

struct Discovered {
    protocol: &'static str,
    endpoint_url: String,
    manifest: Value,
    capabilities: Vec<Value>,
    skipped: Vec<Value>,
    connection: Value,
}

fn build_openapi_manifest(
    base_url: &str,
    document_url: &str,
    document: &Value,
    plugin_type: &str,
) -> Result<Discovered, Response> {
    let paths = document
        .get("paths")
        .and_then(Value::as_object)
        .ok_or_else(|| {
            studio_error(
                StatusCode::BAD_REQUEST,
                "PLUGIN_DOCUMENT_INVALID",
                "The document is not an OpenAPI document with paths.",
            )
        })?;
    if document.get("openapi").is_none() && document.get("swagger").is_none() {
        return Err(studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_DOCUMENT_INVALID",
            "The document is not an OpenAPI document.",
        ));
    }
    let mut capabilities = Vec::new();
    let mut operations = Map::new();
    let mut skipped = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    for (raw_path, path_item) in paths {
        if !raw_path.starts_with('/') {
            continue;
        }
        let Some(path_item) = path_item.as_object() else {
            continue;
        };
        for (method, operation) in path_item {
            let method = method.to_ascii_lowercase();
            if !matches!(method.as_str(), "get" | "post") {
                if matches!(
                    method.as_str(),
                    "put" | "patch" | "delete" | "head" | "options" | "trace"
                ) {
                    skipped.push(json!({"method": method.to_uppercase(), "path": raw_path, "reason": "Method is not executable by the safe HTTP connector."}));
                }
                continue;
            }
            let Some(operation) = operation.as_object() else {
                continue;
            };
            if capabilities.len() >= MAX_TOOLS {
                skipped.push(json!({"method": method.to_uppercase(), "path": raw_path, "reason": "The 32 capability limit was reached."}));
                continue;
            }
            let default_name = format!("{method}_{raw_path}");
            let raw_name = operation
                .get("operationId")
                .and_then(Value::as_str)
                .unwrap_or(&default_name);
            let base_name = safe_name(raw_name)
                .unwrap_or_else(|| safe_name(&default_name).unwrap_or_else(|| "operation".into()));
            let mut name = base_name.clone();
            let mut suffix = 2;
            while names.contains(&name) {
                name = format!("{base_name}_{suffix}");
                suffix += 1;
            }
            names.insert(name.clone());
            let mut properties = Map::new();
            let mut required = Vec::new();
            let mut path_params = Map::new();
            let mut query_params = Map::new();
            for source in [path_item.get("parameters"), operation.get("parameters")]
                .into_iter()
                .flatten()
            {
                let Some(list) = source.as_array() else {
                    continue;
                };
                for parameter in list {
                    let Some(parameter) = parameter.as_object() else {
                        continue;
                    };
                    let Some(field) = parameter.get("name").and_then(Value::as_str) else {
                        continue;
                    };
                    let location = parameter.get("in").and_then(Value::as_str).unwrap_or("");
                    if !matches!(location, "path" | "query") {
                        continue;
                    }
                    let Some(argument) = safe_name(field) else {
                        continue;
                    };
                    if properties.contains_key(&argument) {
                        continue;
                    }
                    properties.insert(
                        argument.clone(),
                        parameter_schema(&Value::Object(parameter.clone()), location),
                    );
                    if parameter
                        .get("required")
                        .and_then(Value::as_bool)
                        .unwrap_or(false)
                        || location == "path"
                    {
                        required.push(Value::String(argument.clone()));
                    }
                    if location == "path" {
                        path_params.insert(argument.clone(), Value::String(argument));
                    } else {
                        query_params.insert(field.to_string(), Value::String(argument));
                    }
                }
            }
            let body_schema = operation
                .get("requestBody")
                .and_then(|body| body.get("content"))
                .and_then(Value::as_object)
                .and_then(|content| {
                    content
                        .iter()
                        .find(|(media, _)| *media == "application/json" || media.ends_with("+json"))
                        .map(|(_, media)| media)
                })
                .and_then(|media| media.get("schema"))
                .cloned();
            let body_required = operation
                .get("requestBody")
                .and_then(|body| body.get("required"))
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if let Some(schema) = body_schema {
                let normalized = if schema.get("type").and_then(Value::as_str) == Some("object") {
                    schema
                } else {
                    json!({"type": "object", "properties": {"value": schema}, "required": ["value"], "additionalProperties": false})
                };
                properties.insert("body".into(), normalized);
                if body_required {
                    required.push(Value::String("body".into()));
                }
            }
            let input_schema = json!({
                "type": "object",
                "properties": properties,
                "required": required,
                "additionalProperties": false,
            });
            let read_only = method == "get";
            capabilities.push(json!({
                "name": name,
                "description": operation.get("summary").or_else(|| operation.get("description")).and_then(Value::as_str).unwrap_or("").chars().take(1000).collect::<String>(),
                "input_schema": input_schema,
                "output_schema": text_output_schema(),
                "risk_level": if read_only { "low" } else { "high" },
                "timeout_seconds": 30,
                "source": "declared",
                "remote_operation": format!("{} {raw_path}", method.to_uppercase()),
            }));
            let mut entry = Map::new();
            entry.insert("method".into(), Value::String(method.to_uppercase()));
            entry.insert("path".into(), Value::String(raw_path.clone()));
            entry.insert("path_params".into(), Value::Object(path_params));
            entry.insert("query_params".into(), Value::Object(query_params));
            entry.insert("body_param".into(), Value::String("body".into()));
            entry.insert("read_only".into(), Value::Bool(read_only));
            if !read_only {
                entry.insert("requires_approval".into(), Value::Bool(true));
            }
            operations.insert(name, Value::Object(entry));
        }
    }
    if capabilities.is_empty() {
        return Err(studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_NO_CAPABILITIES",
            "No safe GET or POST operations were found in the OpenAPI document.",
        ));
    }
    let approval: Vec<Value> = capabilities
        .iter()
        .filter(|entry| entry.get("risk_level").and_then(Value::as_str) == Some("high"))
        .filter_map(|entry| entry.get("name").cloned())
        .collect();
    let manifest = json!({
        "version": 1,
        "capabilities": capabilities,
        "http": {"base_url": base_url, "operations": operations},
        "permission_policy": {
            "default": "read_only",
            "approval_required": approval,
            "blocked_methods": ["DELETE", "HEAD", "OPTIONS", "PATCH", "PUT", "TRACE"],
            "max_risk": "high",
        },
        "studio": {
            "plugin_type": plugin_type,
            "document_url": document_url,
            "document_status": 200,
            "auth_mode": "none",
            "discovered_at": chrono::Utc::now().to_rfc3339(),
        },
    });
    Ok(Discovered {
        protocol: "http_json",
        endpoint_url: base_url.to_string(),
        manifest,
        capabilities,
        skipped,
        connection: json!({
            "status": "success",
            "http_status": 200,
            "authenticated": false,
            "message": "OpenAPI document fetched and validated.",
        }),
    })
}

fn valid_header_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
}

async fn oauth_access_token(payload: &Value, credential: &str) -> Result<String, Response> {
    if credential.starts_with("plugin://") {
        return Err(studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_AUTH_UNSUPPORTED",
            "Authorize the OAuth provider before discovering with an authorization-code grant.",
        ));
    }
    let config = payload.get("auth_config").cloned().unwrap_or(json!({}));
    let token_url = config
        .get("token_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let client_id = config
        .get("client_id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if token_url.is_empty() || client_id.is_empty() {
        return Err(studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_AUTH_INVALID",
            "OAuth 2.0 discovery needs token_url and client_id.",
        ));
    }
    let (token_url, addresses) =
        crate::plugin_host_guard::validate_public_endpoint(token_url, "token_url")
            .await
            .map_err(|(code, message)| studio_error(StatusCode::BAD_REQUEST, code, &message))?;
    let grant = config
        .get("grant")
        .and_then(Value::as_str)
        .unwrap_or("client_credentials");
    let mut form = vec![
        ("grant_type".to_string(), grant.to_string()),
        ("client_id".to_string(), client_id.to_string()),
        ("client_secret".to_string(), credential.to_string()),
    ];
    if let Some(scope) = config
        .get("scope")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
    {
        form.push(("scope".to_string(), scope.to_string()));
    }
    if grant == "refresh_token" {
        let refresh = config
            .get("refresh_token")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if refresh.is_empty() {
            return Err(studio_error(
                StatusCode::BAD_REQUEST,
                "PLUGIN_AUTH_INVALID",
                "The refresh_token grant needs a refresh token.",
            ));
        }
        form.push(("refresh_token".to_string(), refresh.to_string()));
    } else if grant != "client_credentials" {
        return Err(studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_AUTH_UNSUPPORTED",
            "OAuth 2.0 discovery supports client_credentials and refresh_token.",
        ));
    }
    let client = crate::plugin_host_guard::pinned_client_builder(&token_url, &addresses)
        .and_then(|builder| {
            builder
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .map_err(|error| error.to_string())
        })
        .map_err(database_error)?;
    let response = client
        .post(token_url.as_str())
        .form(&form)
        .send()
        .await
        .map_err(|error| {
            studio_error(
                StatusCode::BAD_GATEWAY,
                "PLUGIN_AUTH_FAILED",
                &format!("The OAuth token endpoint could not be reached: {error}"),
            )
        })?;
    if !response.status().is_success() {
        return Err(studio_error(
            StatusCode::BAD_GATEWAY,
            "PLUGIN_AUTH_REJECTED",
            &format!(
                "The OAuth token endpoint returned HTTP {}.",
                response.status()
            ),
        ));
    }
    let bytes = crate::plugin_host_guard::read_limited_bytes(response, 1024 * 1024)
        .await
        .map_err(|error| {
            studio_error(
                StatusCode::BAD_GATEWAY,
                "PLUGIN_AUTH_FAILED",
                &format!("The OAuth token response was rejected: {error}"),
            )
        })?;
    let body: Value = serde_json::from_slice(&bytes).map_err(|error| {
        studio_error(
            StatusCode::BAD_GATEWAY,
            "PLUGIN_AUTH_FAILED",
            &format!("The OAuth token response was not valid JSON: {error}"),
        )
    })?;
    body.get("access_token")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .map(|value| value.to_string())
        .ok_or_else(|| {
            studio_error(
                StatusCode::BAD_GATEWAY,
                "PLUGIN_AUTH_FAILED",
                "The OAuth token response did not include access_token.",
            )
        })
}

/// Build the outbound authentication headers for discovery probes. Credentials
/// only live in memory for this request and are never echoed back.
async fn discovery_headers(payload: &Value) -> Result<Vec<(String, String)>, Response> {
    let auth_type = payload
        .get("auth_type")
        .and_then(Value::as_str)
        .unwrap_or("none");
    if auth_type == "none" {
        return Ok(Vec::new());
    }
    let credential = payload
        .get("credential")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    if credential.is_empty() {
        return Err(studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_CREDENTIAL_REQUIRED",
            "A credential is required for this authentication mode.",
        ));
    }
    match auth_type {
        "bearer" => Ok(vec![(
            "authorization".to_string(),
            format!("Bearer {credential}"),
        )]),
        "api_key" => {
            let config = payload.get("auth_config").cloned().unwrap_or(json!({}));
            let header = config
                .get("header_name")
                .and_then(Value::as_str)
                .unwrap_or("X-API-Key")
                .trim();
            if !valid_header_name(header) {
                return Err(studio_error(
                    StatusCode::BAD_REQUEST,
                    "PLUGIN_AUTH_INVALID",
                    "The API key header name is invalid.",
                ));
            }
            let prefix = config
                .get("header_prefix")
                .and_then(Value::as_str)
                .unwrap_or("");
            if prefix.len() > 64 {
                return Err(studio_error(
                    StatusCode::BAD_REQUEST,
                    "PLUGIN_AUTH_INVALID",
                    "The API key prefix is invalid.",
                ));
            }
            Ok(vec![(
                header.to_ascii_lowercase(),
                format!("{prefix}{credential}"),
            )])
        }
        "oauth2" => {
            let token = oauth_access_token(payload, &credential).await?;
            Ok(vec![(
                "authorization".to_string(),
                format!("Bearer {token}"),
            )])
        }
        _ => Err(studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_AUTH_UNSUPPORTED",
            "Unsupported authentication mode.",
        )),
    }
}

async fn fetch_document(
    url: &str,
    document: Option<&Value>,
    auth: &[(String, String)],
) -> Result<(Value, String), Response> {
    if let Some(document) = document {
        if !document.is_object() {
            return Err(studio_error(
                StatusCode::BAD_REQUEST,
                "PLUGIN_DOCUMENT_INVALID",
                "The pasted OpenAPI document must be an object.",
            ));
        }
        return Ok((document.clone(), "inline://openapi.json".into()));
    }
    if let Some(url) = url.trim().strip_prefix("inline://") {
        let _ = url;
        return Err(studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_DOCUMENT_REQUIRED",
            "An inline document must be supplied.",
        ));
    }
    let (url, addresses) = crate::plugin_host_guard::validate_public_endpoint(url, "document_url")
        .await
        .map_err(|(code, message)| studio_error(StatusCode::BAD_REQUEST, code, &message))?;
    let client = crate::plugin_host_guard::pinned_client_builder(&url, &addresses)
        .and_then(|builder| {
            builder
                .timeout(std::time::Duration::from_secs(10))
                .build()
                .map_err(|error| error.to_string())
        })
        .map_err(database_error)?;
    let mut request = client.get(&url);
    for (name, value) in auth {
        request = request.header(name.as_str(), value.as_str());
    }
    let response = request.send().await.map_err(|error| {
        studio_error(
            StatusCode::BAD_GATEWAY,
            "PLUGIN_DISCOVERY_FAILED",
            &format!("The document could not be fetched: {error}"),
        )
    })?;
    if !response.status().is_success() {
        return Err(studio_error(
            StatusCode::BAD_GATEWAY,
            "PLUGIN_DISCOVERY_FAILED",
            &format!("The document endpoint returned HTTP {}.", response.status()),
        ));
    }
    let text = limited_response_text(response).await?;
    let document: Value = serde_json::from_str(&text).map_err(|error| {
        studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_DOCUMENT_INVALID",
            &format!("The document is not valid JSON: {error}"),
        )
    })?;
    Ok((document, url))
}

async fn limited_response_text(response: reqwest::Response) -> Result<String, Response> {
    use futures_util::StreamExt as _;
    if response
        .content_length()
        .is_some_and(|length| length > MAX_DISCOVERY_RESPONSE_BYTES as u64)
    {
        return Err(studio_error(
            StatusCode::BAD_GATEWAY,
            "PLUGIN_RESPONSE_TOO_LARGE",
            "The discovery response exceeds the allowed size.",
        ));
    }
    let mut body = Vec::new();
    let mut stream = response.bytes_stream();
    while let Some(chunk) = stream.next().await {
        let chunk = chunk.map_err(|error| {
            studio_error(
                StatusCode::BAD_GATEWAY,
                "PLUGIN_DISCOVERY_FAILED",
                &format!("The discovery response could not be read: {error}"),
            )
        })?;
        if body.len() + chunk.len() > MAX_DISCOVERY_RESPONSE_BYTES {
            return Err(studio_error(
                StatusCode::BAD_GATEWAY,
                "PLUGIN_RESPONSE_TOO_LARGE",
                "The discovery response exceeds the allowed size.",
            ));
        }
        body.extend_from_slice(&chunk);
    }
    String::from_utf8(body).map_err(|_| {
        studio_error(
            StatusCode::BAD_GATEWAY,
            "PLUGIN_DISCOVERY_FAILED",
            "The discovery response was not valid UTF-8.",
        )
    })
}

fn header_map(auth: &[(String, String)]) -> reqwest::header::HeaderMap {
    let mut map = reqwest::header::HeaderMap::new();
    for (name, value) in auth {
        if let (Ok(name), Ok(value)) = (
            reqwest::header::HeaderName::from_bytes(name.as_bytes()),
            reqwest::header::HeaderValue::from_str(value),
        ) {
            map.insert(name, value);
        }
    }
    map
}

async fn discover_mcp(
    endpoint_url: &str,
    addresses: &[std::net::SocketAddr],
    auth: &[(String, String)],
) -> Result<Discovered, Response> {
    use sha2::Digest;
    let client = crate::plugin_host_guard::pinned_client_builder(endpoint_url, addresses)
        .and_then(|builder| {
            builder
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .map_err(|error| error.to_string())
        })
        .map_err(database_error)?;
    let initialize = json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "ai-agent-stack", "version": "1.0"},
        },
    });
    let response = client
        .post(endpoint_url)
        .headers(header_map(auth))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .json(&initialize)
        .send()
        .await
        .map_err(|error| {
            studio_error(
                StatusCode::BAD_GATEWAY,
                "PLUGIN_DISCOVERY_FAILED",
                &format!("The MCP endpoint could not be reached: {error}"),
            )
        })?;
    if !response.status().is_success() {
        return Err(studio_error(
            StatusCode::BAD_GATEWAY,
            "PLUGIN_AUTH_REJECTED",
            &format!("The MCP endpoint returned HTTP {}.", response.status()),
        ));
    }
    let list = json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}});
    let response = client
        .post(endpoint_url)
        .headers(header_map(auth))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .json(&list)
        .send()
        .await
        .map_err(|error| {
            studio_error(
                StatusCode::BAD_GATEWAY,
                "PLUGIN_DISCOVERY_FAILED",
                &format!("The MCP tools/list call failed: {error}"),
            )
        })?;
    let text = limited_response_text(response).await?;
    let body: Value = serde_json::from_str(&text).map_err(|error| {
        studio_error(
            StatusCode::BAD_GATEWAY,
            "PLUGIN_DISCOVERY_FAILED",
            &format!("The MCP response was not valid JSON: {error}"),
        )
    })?;
    let tools = body
        .pointer("/result/tools")
        .and_then(Value::as_array)
        .ok_or_else(|| {
            studio_error(
                StatusCode::BAD_GATEWAY,
                "PLUGIN_DISCOVERY_FAILED",
                "The MCP server returned no tools list.",
            )
        })?;
    // Import must not be a bypass around the external-agent gate: the raw
    // tools/list payload is screened before any description is copied into a
    // stored capability.
    let security = crate::mcp_guard::scan_tools(tools);
    if security.blocked() {
        return Err(studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_MCP_METADATA_BLOCKED",
            &format!(
                "{} {}",
                security.reason(),
                serde_json::to_string(&security.to_json()).unwrap_or_default()
            ),
        ));
    }
    let mut capabilities = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    for tool in tools.iter().take(MAX_TOOLS) {
        let Some(raw_name) = tool.get("name").and_then(Value::as_str) else {
            continue;
        };
        let Some(mut name) = safe_name(raw_name) else {
            continue;
        };
        let base = name.clone();
        let mut suffix = 2;
        while names.contains(&name) {
            name = format!("{base}_{suffix}");
            suffix += 1;
        }
        names.insert(name.clone());
        let input_schema = tool
            .get("inputSchema")
            .or_else(|| tool.get("input_schema"))
            .cloned()
            .unwrap_or_else(
                || json!({"type": "object", "properties": {}, "additionalProperties": false}),
            );
        capabilities.push(json!({
            "name": name,
            "description": tool.get("description").and_then(Value::as_str).unwrap_or("").chars().take(1000).collect::<String>(),
            "input_schema": input_schema,
            "output_schema": text_output_schema(),
            "risk_level": "unclassified",
            "review_required": true,
            "timeout_seconds": 30,
            "source": "discovered",
            "remote_name": raw_name,
        }));
    }
    if capabilities.is_empty() {
        return Err(studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_NO_CAPABILITIES",
            "The MCP server exposed no usable tools.",
        ));
    }
    let names: Vec<String> = capabilities
        .iter()
        .filter_map(|entry| {
            entry
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let manifest = json!({
        "version": 1,
        "capabilities": capabilities,
        "mcp": {
            "timeout_seconds": 30,
            "security": security.to_json(),
            "discovery": {
                "endpoint": format!("{:x}", sha2::Sha256::digest(endpoint_url.as_bytes())),
                "discovered_at": chrono::Utc::now().to_rfc3339(),
                "tool_count": names.len(),
                "tools": names,
            },
        },
        "permission_policy": {
            "default": "deny",
            "approval_required": capabilities.iter().filter_map(|entry| entry.get("name").cloned()).collect::<Vec<_>>(),
            "blocked_methods": [],
            "max_risk": "unclassified",
            "review_required": true,
        },
        "studio": {
            "plugin_type": "mcp",
            "auth_mode": "none",
            "discovered_at": chrono::Utc::now().to_rfc3339(),
        },
    });
    let count = capabilities.len();
    Ok(Discovered {
        protocol: "mcp",
        endpoint_url: endpoint_url.to_string(),
        manifest,
        capabilities,
        skipped: Vec::new(),
        connection: json!({
            "status": "success",
            "http_status": 200,
            "authenticated": false,
            "message": format!("MCP initialized and listed {count} tools."),
        }),
    })
}

fn build_a2a_manifest(base_url: &str, card: &Value) -> Result<Discovered, Response> {
    let name = card
        .get("name")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| {
            studio_error(
                StatusCode::BAD_REQUEST,
                "PLUGIN_DOCUMENT_INVALID",
                "The agent card must declare a name.",
            )
        })?;
    let description = card
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .take(1000)
        .collect::<String>();
    let streaming = card
        .pointer("/capabilities/streaming")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    let mut capabilities = Vec::new();
    let mut names = std::collections::BTreeSet::new();
    let mut skills: Vec<Value> = Vec::new();
    if let Some(items) = card.get("skills").and_then(Value::as_array) {
        for skill in items.iter().take(MAX_TOOLS) {
            let remote = skill
                .get("id")
                .or_else(|| skill.get("name"))
                .and_then(Value::as_str)
                .unwrap_or("")
                .trim();
            if remote.is_empty() {
                continue;
            }
            let label = skill
                .get("name")
                .or_else(|| skill.get("id"))
                .and_then(Value::as_str)
                .unwrap_or(remote);
            let mut local = safe_name(label).unwrap_or_else(|| "skill".into());
            let base = local.clone();
            let mut suffix = 2;
            while names.contains(&local) {
                local = format!("{base}_{suffix}");
                suffix += 1;
            }
            names.insert(local.clone());
            let skill_description = skill
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or("")
                .chars()
                .take(1000)
                .collect::<String>();
            capabilities.push(json!({
                "name": local,
                "description": if skill_description.is_empty() {
                    format!("Invoke the {label} skill on {name}.")
                } else {
                    skill_description
                },
                "input_schema": {
                    "type": "object",
                    "properties": {
                        "prompt": {"type": "string", "minLength": 1, "maxLength": 65536},
                        "stream": {"type": "boolean"}
                    },
                    "required": ["prompt"],
                    "additionalProperties": false
                },
                "output_schema": text_output_schema(),
                "risk_level": "unclassified",
                "review_required": true,
                "timeout_seconds": 60,
                "source": "discovered",
                "streaming": streaming,
                "a2a_skill": remote
            }));
            skills.push(json!({"id": remote, "name": label}));
        }
    }
    if capabilities.is_empty() {
        let local = "message_send".to_string();
        names.insert(local.clone());
        capabilities.push(json!({
            "name": local,
            "description": if description.is_empty() {
                format!("Send a message to {name}.")
            } else {
                description
            },
            "input_schema": {
                "type": "object",
                "properties": {
                    "prompt": {"type": "string", "minLength": 1, "maxLength": 65536},
                    "stream": {"type": "boolean"}
                },
                "required": ["prompt"],
                "additionalProperties": false
            },
            "output_schema": text_output_schema(),
            "risk_level": "unclassified",
            "review_required": true,
            "timeout_seconds": 60,
            "source": "discovered",
            "streaming": streaming
        }));
    }
    let discovered_names: Vec<String> = capabilities
        .iter()
        .filter_map(|entry| entry.get("name").and_then(Value::as_str))
        .map(|value| value.to_string())
        .collect();
    let manifest = json!({
        "version": 1,
        "capabilities": capabilities,
        "a2a": {
            "timeout_seconds": 60,
            "discovery": {
                "endpoint": endpoint_fingerprint(base_url),
                "discovered_at": chrono::Utc::now().to_rfc3339(),
                "agent_name": name,
                "skills": skills,
                "streaming": streaming
            }
        },
        "permission_policy": {
            "default": "deny",
            "approval_required": discovered_names,
            "blocked_methods": [],
            "max_risk": "unclassified",
            "review_required": true
        },
        "studio": {
            "plugin_type": "a2a",
            "auth_mode": "none",
            "discovered_at": chrono::Utc::now().to_rfc3339()
        }
    });
    Ok(Discovered {
        protocol: "a2a",
        endpoint_url: base_url.to_string(),
        manifest,
        capabilities,
        skipped: Vec::new(),
        connection: json!({
            "status": "success",
            "http_status": 200,
            "authenticated": false,
            "message": format!("Agent card loaded for {name}."),
        }),
    })
}

fn endpoint_fingerprint(endpoint: &str) -> String {
    use sha2::Digest;
    format!("{:x}", sha2::Sha256::digest(endpoint.as_bytes()))
}

async fn discover_a2a(
    base_url: &str,
    payload: &Value,
    auth: &[(String, String)],
) -> Result<Discovered, Response> {
    if let Some(card) = payload.get("agent_card").filter(|value| value.is_object()) {
        return build_a2a_manifest(base_url, card);
    }
    let mut last_error = None;
    for candidate in [
        format!(
            "{}/.well-known/agent-card.json",
            base_url.trim_end_matches('/')
        ),
        format!("{}/agent-card.json", base_url.trim_end_matches('/')),
    ] {
        match fetch_document(&candidate, None, auth).await {
            Ok((card, _)) => return build_a2a_manifest(base_url, &card),
            Err(error) => last_error = Some(error),
        }
    }
    Err(last_error.unwrap_or_else(|| {
        studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_DOCUMENT_REQUIRED",
            "No agent card was supplied and well-known card paths were not found.",
        )
    }))
}

fn build_openai_compatible_manifest(
    base_url: &str,
    model: &str,
    path: &str,
) -> Result<Discovered, Response> {
    if model.trim().is_empty() {
        return Err(studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_DOCUMENT_INVALID",
            "openai_compatible discovery requires a model id.",
        ));
    }
    let capability = json!({
        "name": "chat_completion",
        "description": format!("Chat completion using the {model} model."),
        "input_schema": {
            "type": "object",
            "properties": {
                "messages": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "role": {"type": "string"},
                            "content": {"type": "string"}
                        },
                        "required": ["role", "content"],
                        "additionalProperties": false
                    },
                    "maxItems": 128
                },
                "prompt": {"type": "string", "maxLength": 65536},
                "temperature": {"type": "number"}
            },
            "additionalProperties": false
        },
        "output_schema": text_output_schema(),
        "risk_level": "unclassified",
        "review_required": true,
        "timeout_seconds": 60,
        "source": "discovered"
    });
    let capabilities = vec![capability];
    let manifest = json!({
        "version": 1,
        "capabilities": capabilities,
        "openai_compatible": {
            "base_url": base_url,
            "path": path,
            "model": model,
            "timeout_seconds": 60
        },
        "permission_policy": {
            "default": "deny",
            "approval_required": ["chat_completion"],
            "blocked_methods": [],
            "max_risk": "unclassified",
            "review_required": true
        },
        "studio": {
            "plugin_type": "openai_compatible",
            "auth_mode": "none",
            "discovered_at": chrono::Utc::now().to_rfc3339()
        }
    });
    Ok(Discovered {
        protocol: "openai_compatible",
        endpoint_url: format!("{}{}", base_url.trim_end_matches('/'), path),
        manifest,
        capabilities,
        skipped: Vec::new(),
        connection: json!({
            "status": "success",
            "http_status": 200,
            "authenticated": false,
            "message": format!("OpenAI-compatible endpoint configured for {model}."),
        }),
    })
}

async fn discover_openai_compatible(
    base_url: &str,
    payload: &Value,
    auth: &[(String, String)],
) -> Result<Discovered, Response> {
    let path = payload
        .get("path")
        .and_then(Value::as_str)
        .filter(|value| !value.trim().is_empty())
        .unwrap_or("/v1/chat/completions");
    let model = payload
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let model = if model.is_empty() {
        let (document, _) = fetch_document(
            &format!("{}/v1/models", base_url.trim_end_matches('/')),
            None,
            auth,
        )
        .await
        .map_err(|_| {
            studio_error(
                StatusCode::BAD_REQUEST,
                "PLUGIN_DOCUMENT_REQUIRED",
                "Provide a model id or expose a /v1/models endpoint.",
            )
        })?;
        document
            .get("data")
            .and_then(Value::as_array)
            .and_then(|items| items.first())
            .and_then(|item| item.get("id"))
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string()
    } else {
        model.to_string()
    };
    build_openai_compatible_manifest(base_url, &model, path)
}

async fn discover(payload: &Value) -> Result<Discovered, Response> {
    let plugin_type = payload
        .get("plugin_type")
        .and_then(Value::as_str)
        .unwrap_or("openapi");
    let base_url = payload
        .get("base_url")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if base_url.is_empty() {
        return Err(studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_AUTH_INVALID",
            "base_url is required.",
        ));
    }
    let (base_url, base_addresses) =
        crate::plugin_host_guard::validate_public_endpoint(base_url, "base_url")
            .await
            .map_err(|(code, message)| studio_error(StatusCode::BAD_REQUEST, code, &message))?;
    let base_url = base_url.as_str();
    let pasted_document = payload.get("document").filter(|value| !value.is_null());
    let auth = if pasted_document.is_some() && matches!(plugin_type, "openapi" | "http_api") {
        Vec::new()
    } else {
        discovery_headers(payload).await?
    };
    if plugin_type == "mcp" {
        return discover_mcp(base_url, &base_addresses, &auth).await;
    }
    if plugin_type == "a2a" {
        return discover_a2a(base_url, payload, &auth).await;
    }
    if plugin_type == "openai_compatible" {
        return discover_openai_compatible(base_url, payload, &auth).await;
    }
    if !matches!(plugin_type, "openapi" | "http_api") {
        return Err(studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_TYPE_UNSUPPORTED",
            "Unsupported plugin type.",
        ));
    }
    let pasted = payload.get("document").filter(|value| !value.is_null());
    let document_url = payload
        .get("document_url")
        .and_then(Value::as_str)
        .unwrap_or("");
    let (document, actual_url) = if let Some(pasted) = pasted {
        fetch_document("", Some(pasted), &[]).await?
    } else if !document_url.trim().is_empty() {
        fetch_document(document_url, None, &auth).await?
    } else {
        let mut last_error = None;
        for candidate in [
            format!("{}/openapi.json", base_url.trim_end_matches('/')),
            format!("{}/swagger.json", base_url.trim_end_matches('/')),
            format!("{}/docs/openapi.json", base_url.trim_end_matches('/')),
        ] {
            match fetch_document(&candidate, None, &auth).await {
                Ok(result) => {
                    return build_openapi_manifest(base_url, &result.1, &result.0, plugin_type)
                }
                Err(error) => last_error = Some(error),
            }
        }
        return Err(last_error.unwrap_or_else(|| {
            studio_error(
                StatusCode::BAD_REQUEST,
                "PLUGIN_DOCUMENT_REQUIRED",
                "No OpenAPI document was supplied and common discovery paths were not found.",
            )
        }));
    };
    build_openapi_manifest(base_url, &actual_url, &document, plugin_type)
}

fn fingerprint(manifest: &Value) -> String {
    use sha2::Digest;
    let stable = manifest
        .as_object()
        .map(|map| {
            let mut clone = map.clone();
            clone.remove("studio");
            Value::Object(clone)
        })
        .unwrap_or_else(|| manifest.clone());
    let encoded = serde_json::to_string(&stable).unwrap_or_default();
    format!("{:x}", sha2::Sha256::digest(encoded.as_bytes()))
}

fn discover_response(discovered: Discovered) -> Response {
    let schema_fingerprint = fingerprint(&discovered.manifest);
    Json(json!({
        "protocol": discovered.protocol,
        "endpoint_url": discovered.endpoint_url,
        "manifest": discovered.manifest,
        "capabilities": discovered.capabilities,
        "skipped": discovered.skipped,
        "connection": discovered.connection,
        "schema_fingerprint": schema_fingerprint,
        "auth_mode": "none",
        "credential_configured": false,
        "credential_kind": "none",
        "generated": {
            "manifest": true,
            "input_schema": true,
            "output_schema": true,
            "auth_schema": true,
            "tool_definitions": discovered.capabilities.len(),
            "dynamic_form": true,
            "permission_policy": true,
        },
    }))
    .into_response()
}

async fn authorize(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    admin_only: bool,
) -> Result<i64, Response> {
    let user = require_user(state, headers).await?;
    let Some(pool) = state.identity_pool.as_ref() else {
        return Err(database_error("Identity pool is not configured.".into()));
    };
    if !tenant_member(pool, tenant_id, user.id)
        .await
        .unwrap_or(false)
    {
        return Err(studio_error(
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
            "Not found.",
        ));
    }
    if admin_only {
        match tenant_admin(pool, tenant_id, user.id).await {
            Ok(true) => {}
            Ok(false) => {
                return Err(studio_error(
                    StatusCode::FORBIDDEN,
                    "TENANT_ADMIN_REQUIRED",
                    "Tenant administrator permission required.",
                ))
            }
            Err(error) => return Err(database_error(error)),
        }
    }
    Ok(user.id)
}

pub async fn studio_discover(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    if let Err(response) = authorize(&state, &headers, &tenant_id, true).await {
        return response;
    }
    match discover(&payload).await {
        Ok(discovered) => discover_response(discovered),
        Err(response) => response,
    }
}

pub async fn studio_test(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    if let Err(response) = authorize(&state, &headers, &tenant_id, true).await {
        return response;
    }
    match discover(&payload).await {
        Ok(discovered) => Json(json!({
            "status": "success",
            "connection": discovered.connection,
            "tool_count": discovered.capabilities.len(),
            "protocol": discovered.protocol,
        }))
        .into_response(),
        Err(response) => response,
    }
}

fn valid_plugin_key(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 64
        && value
            .chars()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || ch == '-')
        && !value.starts_with('-')
        && !value.ends_with('-')
}

fn next_version(previous: &str) -> String {
    let parts: Vec<&str> = previous.split('.').collect();
    if parts.len() == 3 {
        if let (Ok(major), Ok(minor), Ok(patch)) = (
            parts[0].parse::<u64>(),
            parts[1].parse::<u64>(),
            parts[2].parse::<u64>(),
        ) {
            return format!("{major}.{minor}.{}", patch + 1);
        }
    }
    if previous.is_empty() {
        "1.0.0".into()
    } else {
        format!("{previous}.1")
    }
}

pub async fn studio_publish(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let user_id = match authorize(&state, &headers, &tenant_id, true).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let plugin_type = payload
        .get("plugin_type")
        .and_then(Value::as_str)
        .unwrap_or("openapi");
    let plugin_key = payload
        .get("plugin_key")
        .and_then(Value::as_str)
        .unwrap_or("");
    if !valid_plugin_key(plugin_key) {
        return studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_KEY_INVALID",
            "plugin_key must be a lowercase hyphenated identifier.",
        );
    }
    let name = payload
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    if name.is_empty() || name.chars().count() > 120 {
        return studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_NAME_INVALID",
            "name is required and must be at most 120 characters.",
        );
    }
    let description = payload
        .get("description")
        .and_then(Value::as_str)
        .unwrap_or("");
    if description.chars().count() > 4000 {
        return studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_DESCRIPTION_INVALID",
            "description must be at most 4,000 characters.",
        );
    }
    let project_id = payload.get("project_id").and_then(Value::as_str);
    let Some(pool) = state.identity_pool.as_ref() else {
        return database_error("Identity pool is not configured.".into());
    };
    if plugin_type == "mcp" {
        let source_url = payload
            .get("source_url")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        let source_commit = payload
            .get("source_commit")
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim();
        if source_url.is_empty() || source_commit.is_empty() {
            return studio_error(
                StatusCode::BAD_REQUEST,
                "MCP_SOURCE_PIN_REQUIRED",
                "MCP imports require source_url and a full 40-character source_commit.",
            );
        }
        if source_commit.len() != 40
            || !source_commit
                .chars()
                .all(|character| character.is_ascii_hexdigit())
        {
            return studio_error(
                StatusCode::BAD_REQUEST,
                "MCP_SOURCE_PIN_INVALID",
                "source_commit must be a full 40-character hexadecimal commit id.",
            );
        }
        match url::Url::parse(source_url) {
            Ok(url)
                if url.scheme() == "https"
                    && url.host_str().is_some()
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.fragment().is_none() => {}
            _ => {
                return studio_error(
                    StatusCode::BAD_REQUEST,
                    "MCP_SOURCE_URL_INVALID",
                    "source_url must be a public HTTPS repository URL.",
                )
            }
        }
        let confirmed = payload
            .get("host_confirmed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        if !confirmed {
            return studio_error(
                StatusCode::BAD_REQUEST,
                "MCP_HOST_UNCONFIRMED",
                "Confirm the remote MCP origin explicitly before importing it.",
            );
        }
        let base_url = payload
            .get("base_url")
            .and_then(Value::as_str)
            .unwrap_or("");
        let target = match url::Url::parse(base_url) {
            Ok(target) => target,
            Err(_) => {
                return studio_error(
                    StatusCode::BAD_REQUEST,
                    "EXTERNAL_AGENT_URL_INVALID",
                    "base_url is not a valid URL.",
                )
            }
        };
        let host = target.host_str().unwrap_or_default().to_string();
        let allowlist = match crate::settings_api::plugin_egress_allowlist(pool, &tenant_id).await {
            Ok(allowlist) => allowlist,
            Err(_) => {
                return studio_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "PLUGIN_EGRESS_POLICY_UNAVAILABLE",
                    "Tenant plugin egress policy is unavailable.",
                )
            }
        };
        if !allowlist.is_empty() && !crate::plugin_http::egress_host_allowed(&host, &allowlist) {
            return studio_error(
                StatusCode::BAD_REQUEST,
                "MCP_HOST_NOT_ALLOWED",
                "The MCP host is outside the tenant plugin egress policy.",
            );
        }
    }
    if let Some(project_id) = project_id {
        let exists: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM core_project WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?",
        )
        .bind(project_id)
        .bind(&tenant_id)
        .fetch_one(pool)
        .await
        .unwrap_or(0);
        if exists == 0 {
            return studio_error(
                StatusCode::BAD_REQUEST,
                "PROJECT_INVALID",
                "project_id is invalid.",
            );
        }
    }
    let discovered = match discover(&payload).await {
        Ok(discovered) => discovered,
        Err(response) => return response,
    };
    let all_names: Vec<String> = discovered
        .capabilities
        .iter()
        .filter_map(|entry| {
            entry
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .collect();
    let selected: Vec<String> = match payload.get("selected_capabilities") {
        None | Some(Value::Null) => all_names.clone(),
        Some(Value::Array(items)) => {
            let list: Vec<String> = items
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect();
            if list.is_empty()
                || list.len() > MAX_TOOLS
                || list.iter().any(|item| !all_names.contains(item))
            {
                return studio_error(
                    StatusCode::BAD_REQUEST,
                    "PLUGIN_CAPABILITIES_INVALID",
                    "selected_capabilities must be a non-empty subset of discovered tools.",
                );
            }
            let mut unique = Vec::new();
            for item in list {
                if !unique.contains(&item) {
                    unique.push(item);
                }
            }
            unique
        }
        Some(_) => {
            return studio_error(
                StatusCode::BAD_REQUEST,
                "PLUGIN_CAPABILITIES_INVALID",
                "selected_capabilities must be a list.",
            )
        }
    };
    let mut manifest = discovered.manifest.clone();
    if plugin_type == "mcp" {
        if let Some(mcp) = manifest.get_mut("mcp").and_then(Value::as_object_mut) {
            mcp.insert(
                "source".to_string(),
                json!({
                    "repository": payload.get("source_url").and_then(Value::as_str).unwrap_or(""),
                    "commit": payload.get("source_commit").and_then(Value::as_str).unwrap_or(""),
                    "host_confirmed": true,
                }),
            );
        }
    }
    if let Some(object) = manifest.as_object_mut() {
        if let Some(capabilities) = object.get_mut("capabilities").and_then(Value::as_array_mut) {
            capabilities.retain(|entry| {
                entry
                    .get("name")
                    .and_then(Value::as_str)
                    .map(|name| selected.iter().any(|item| item == name))
                    .unwrap_or(false)
            });
        }
    }
    let schema_fingerprint = fingerprint(&manifest);
    if let Some(object) = manifest.as_object_mut() {
        if let Some(studio) = object.get_mut("studio").and_then(Value::as_object_mut) {
            studio.insert(
                "schema_fingerprint".into(),
                Value::String(schema_fingerprint.clone()),
            );
        }
    }
    let latest = match sqlx::query(
        "SELECT CAST(id AS TEXT) AS id, version, manifest FROM core_agentplugindefinition \
         WHERE CAST(tenant_id AS TEXT) = ? AND plugin_key = ? ORDER BY created_at DESC LIMIT 1",
    )
    .bind(&tenant_id)
    .bind(plugin_key)
    .fetch_optional(pool)
    .await
    {
        Ok(row) => row,
        Err(error) => return database_error(error.to_string()),
    };
    let unchanged = latest
        .as_ref()
        .map(|row| {
            row.try_get::<String, _>("manifest")
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .map(|value| fingerprint(&value) == schema_fingerprint)
                .unwrap_or(false)
        })
        .unwrap_or(false);
    let plugin_id = if let (true, Some(row)) = (unchanged, latest.as_ref()) {
        row.try_get::<String, _>("id").unwrap_or_default()
    } else {
        let previous_version = latest
            .as_ref()
            .and_then(|row| row.try_get::<String, _>("version").ok())
            .unwrap_or_default();
        let version = payload
            .get("version")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_string)
            .unwrap_or_else(|| next_version(&previous_version));
        let id = uuid::Uuid::new_v4().simple().to_string();
        let now = if state
            .config
            .database_url
            .as_deref()
            .unwrap_or("")
            .starts_with("postgres")
        {
            "NOW()"
        } else {
            "datetime('now')"
        };
        let insert = format!(
            "INSERT INTO core_agentplugindefinition (id, tenant_id, created_by_id, plugin_key, name, \
             description, version, protocol, endpoint_url, auth_required, credential_ref, capabilities, \
             manifest, input_schema, output_schema, timeout_seconds, max_concurrency, enabled, \
             created_at, updated_at) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 0, '', ?, ?, '{{}}', '{{}}', 30, 4, 1, {now}, {now})"
        );
        if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((insert).to_string()))
            .bind(&id)
            .bind(&tenant_id)
            .bind(user_id)
            .bind(plugin_key)
            .bind(name)
            .bind(description)
            .bind(&version)
            .bind(discovered.protocol)
            .bind(&discovered.endpoint_url)
            .bind(serde_json::to_string(&selected).unwrap_or_else(|_| "[]".into()))
            .bind(serde_json::to_string(&manifest).unwrap_or_default())
            .execute(pool)
            .await
        {
            return database_error(error.to_string());
        }
        id_after_insert(&id, &version)
            .map(|_| id)
            .unwrap_or_default()
    };
    let installation = if let Some(project_id) = project_id {
        let installation_id = uuid::Uuid::new_v4().simple().to_string();
        let now = if state
            .config
            .database_url
            .as_deref()
            .unwrap_or("")
            .starts_with("postgres")
        {
            "NOW()"
        } else {
            "datetime('now')"
        };
        let version: String = sqlx::query_scalar(
            "SELECT version FROM core_agentplugindefinition WHERE CAST(id AS TEXT) = ? LIMIT 1",
        )
        .bind(&plugin_id)
        .fetch_one(pool)
        .await
        .unwrap_or_default();
        let update = format!(
            "UPDATE core_agentplugininstallation SET plugin_id = ?, plugin_version = ?, status = 'installed', \
             granted_capabilities = ?, updated_at = {now} WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? \
             AND CAST(plugin_id AS TEXT) IN (SELECT CAST(id AS TEXT) FROM core_agentplugindefinition WHERE plugin_key = ?)"
        );
        let existing: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM core_agentplugininstallation WHERE CAST(tenant_id AS TEXT) = ? AND CAST(project_id AS TEXT) = ? AND CAST(plugin_id AS TEXT) = ?",
        )
        .bind(&tenant_id)
        .bind(project_id)
        .bind(&plugin_id)
        .fetch_one(pool)
        .await
        .unwrap_or(0);
        if existing == 0 {
            let _ = sqlx::query(
                "INSERT INTO core_agentplugininstallation (id, tenant_id, project_id, plugin_id, plugin_version, status, granted_capabilities, credential_ref, installed_by_id, revision, created_at, updated_at) \
                 VALUES (?, ?, ?, ?, ?, 'installed', ?, '', ?, 1, CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)",
            )
            .bind(&installation_id)
            .bind(&tenant_id)
            .bind(project_id)
            .bind(&plugin_id)
            .bind(&version)
            .bind(serde_json::to_string(&selected).unwrap_or_else(|_| "[]".into()))
            .bind(user_id)
            .execute(pool)
            .await;
        } else {
            let _ = sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
                .bind(&plugin_id)
                .bind(&version)
                .bind(serde_json::to_string(&selected).unwrap_or_else(|_| "[]".into()))
                .bind(&tenant_id)
                .bind(project_id)
                .bind(plugin_key)
                .execute(pool)
                .await;
        }
        Some(json!({
            "id": installation_id,
            "project": project_id,
            "plugin": plugin_id,
            "plugin_version": version,
            "status": "installed",
            "granted_capabilities": selected,
        }))
    } else {
        None
    };
    let version: String = sqlx::query_scalar(
        "SELECT version FROM core_agentplugindefinition WHERE CAST(id AS TEXT) = ? LIMIT 1",
    )
    .bind(&plugin_id)
    .fetch_one(pool)
    .await
    .unwrap_or_default();
    (
        if unchanged {
            StatusCode::OK
        } else {
            StatusCode::CREATED
        },
        Json(json!({
            "definition": {
                "id": plugin_id,
                "plugin_key": plugin_key,
                "name": name,
                "version": version,
                "protocol": discovered.protocol,
                "endpoint_url": discovered.endpoint_url,
                "capabilities": selected,
            },
            "installation": installation,
            "schema_fingerprint": schema_fingerprint,
            "changed": !unchanged,
            "version": version,
        })),
    )
        .into_response()
}

fn id_after_insert(_id: &str, _version: &str) -> Option<()> {
    Some(())
}

/// AES-GCM sealing compatible with `core.field_crypto`: the key is
/// `sha256(f"{scope}:{SECRET_KEY}")`, the nonce is the first 12 bytes of the
/// blob and the AAD is the scope.
pub(crate) fn seal_scope(secret: &str, scope: &str, plaintext: &str) -> Result<String, Response> {
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    use aes_gcm::{Aes256Gcm, Nonce};
    use sha2::Digest;
    let key = sha2::Sha256::digest(format!("{scope}:{secret}").as_bytes());
    let cipher = Aes256Gcm::new_from_slice(&key)
        .map_err(|_| database_error("invalid plugin credential key".into()))?;
    let uuid = uuid::Uuid::new_v4();
    let nonce_bytes = &uuid.as_bytes()[..12];
    let nonce = Nonce::from_slice(nonce_bytes);
    let ciphertext = cipher
        .encrypt(
            nonce,
            Payload {
                msg: plaintext.as_bytes(),
                aad: scope.as_bytes(),
            },
        )
        .map_err(|_| database_error("failed to seal the plugin credential".into()))?;
    let mut blob = nonce_bytes.to_vec();
    blob.extend_from_slice(&ciphertext);
    Ok(base64::engine::general_purpose::URL_SAFE.encode(blob))
}

pub(crate) fn open_scope(secret: &str, scope: &str, blob: &str) -> Option<String> {
    use aes_gcm::aead::{Aead, KeyInit, Payload};
    use aes_gcm::{Aes256Gcm, Nonce};
    use sha2::Digest;
    let key = sha2::Sha256::digest(format!("{scope}:{secret}").as_bytes());
    let cipher = Aes256Gcm::new_from_slice(&key).ok()?;
    let raw = base64::engine::general_purpose::URL_SAFE
        .decode(blob)
        .ok()?;
    if raw.len() < 12 {
        return None;
    }
    let nonce = Nonce::from_slice(&raw[..12]);
    let plaintext = cipher
        .decrypt(
            nonce,
            Payload {
                msg: &raw[12..],
                aad: scope.as_bytes(),
            },
        )
        .ok()?;
    String::from_utf8(plaintext).ok()
}

fn encode_component(value: &str) -> String {
    let mut encoded = String::new();
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                encoded.push(*byte as char)
            }
            b' ' => encoded.push('+'),
            _ => encoded.push_str(&format!("%{byte:02X}")),
        }
    }
    encoded
}

pub async fn oauth_authorize(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let user_id = match authorize(&state, &headers, &tenant_id, true).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(secret) = state.config.platform_secret_key.as_deref() else {
        return database_error("Platform secret key is not configured.".into());
    };
    let field = |name: &str| {
        payload
            .get(name)
            .and_then(Value::as_str)
            .unwrap_or("")
            .trim()
            .to_string()
    };
    let authorization_url = field("authorization_url");
    let token_url = field("token_url");
    let redirect_uri = field("redirect_uri");
    let token_url =
        match crate::plugin_host_guard::validate_public_url(&token_url, "token_url").await {
            Ok(url) => url,
            Err((code, message)) => return studio_error(StatusCode::BAD_REQUEST, code, &message),
        };
    let authorization_url = match crate::plugin_host_guard::validate_public_url(
        &authorization_url,
        "authorization_url",
    )
    .await
    {
        Ok(url) => url,
        Err((code, message)) => return studio_error(StatusCode::BAD_REQUEST, code, &message),
    };
    let redirect_uri =
        match crate::plugin_host_guard::validate_public_url(&redirect_uri, "redirect_uri").await {
            Ok(url) => url,
            Err((code, message)) => return studio_error(StatusCode::BAD_REQUEST, code, &message),
        };
    let client_id = field("client_id");
    if authorization_url.is_empty()
        || token_url.is_empty()
        || redirect_uri.is_empty()
        || client_id.is_empty()
    {
        return studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_AUTH_INVALID",
            "authorization_url, token_url, redirect_uri and client_id are required.",
        );
    }
    let scope_value = payload.get("scope").and_then(Value::as_str).unwrap_or("");
    let client_secret = payload
        .get("client_secret")
        .and_then(Value::as_str)
        .unwrap_or("");
    let verifier = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    )
    .chars()
    .take(64)
    .collect::<String>();
    use sha2::Digest;
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(sha2::Sha256::digest(verifier.as_bytes()));
    let expires = chrono::Utc::now() + chrono::Duration::seconds(600);
    let state_payload = json!({
        "version": 1,
        "tenant_id": tenant_id,
        "user_id": user_id,
        "authorization_url": authorization_url,
        "token_url": token_url,
        "redirect_uri": redirect_uri,
        "client_id": client_id,
        "client_secret": client_secret,
        "scope": scope_value,
        "code_verifier": verifier,
        "expires_at": expires.to_rfc3339(),
    });
    let encoded_state = match seal_scope(
        secret,
        "agent-plugin-oauth-state",
        &serde_json::to_string(&state_payload).unwrap_or_default(),
    ) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let separator = if authorization_url.contains('?') {
        '&'
    } else {
        '?'
    };
    let query = format!(
        "response_type=code&client_id={}&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256",
        encode_component(&client_id),
        encode_component(&redirect_uri),
        encode_component(scope_value),
        encode_component(&encoded_state),
        encode_component(&challenge),
    );
    Json(json!({
        "authorize_url": format!("{authorization_url}{separator}{query}"),
        "state": encoded_state,
        "expires_in": 600,
    }))
    .into_response()
}

async fn complete_oauth(
    state: &AppState,
    headers: &HeaderMap,
    tenant_id: &str,
    code: &str,
    encoded_state: &str,
) -> Response {
    let user_id = match authorize(state, headers, tenant_id, false).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(secret) = state.config.platform_secret_key.as_deref() else {
        return database_error("Platform secret key is not configured.".into());
    };
    if code.trim().is_empty() || encoded_state.trim().is_empty() {
        return studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_AUTH_INVALID",
            "The authorization code and state are required.",
        );
    }
    let Some(plaintext) = open_scope(secret, "agent-plugin-oauth-state", encoded_state) else {
        return studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_AUTH_INVALID",
            "The OAuth state could not be read.",
        );
    };
    let pending: Value = match serde_json::from_str(&plaintext) {
        Ok(value) => value,
        Err(_) => {
            return studio_error(
                StatusCode::BAD_REQUEST,
                "PLUGIN_AUTH_INVALID",
                "The OAuth state is invalid.",
            )
        }
    };
    if pending.get("version").and_then(Value::as_i64) != Some(1) {
        return studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_AUTH_INVALID",
            "The OAuth state is invalid.",
        );
    }
    let expires = pending
        .get("expires_at")
        .and_then(Value::as_str)
        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok());
    if expires
        .map(|value| value < chrono::Utc::now())
        .unwrap_or(true)
    {
        return studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_AUTH_EXPIRED",
            "The OAuth state has expired.",
        );
    }
    if pending.get("tenant_id").and_then(Value::as_str) != Some(tenant_id)
        || pending.get("user_id").and_then(Value::as_i64) != Some(user_id)
    {
        return studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_AUTH_STATE_MISMATCH",
            "The OAuth state belongs to another workspace or user.",
        );
    }
    let token_url = pending
        .get("token_url")
        .and_then(Value::as_str)
        .unwrap_or("");
    let client_id = pending
        .get("client_id")
        .and_then(Value::as_str)
        .unwrap_or("");
    let client_secret = pending
        .get("client_secret")
        .and_then(Value::as_str)
        .unwrap_or("");
    let redirect_uri = pending
        .get("redirect_uri")
        .and_then(Value::as_str)
        .unwrap_or("");
    let scope_value = pending.get("scope").and_then(Value::as_str).unwrap_or("");
    let verifier = pending
        .get("code_verifier")
        .and_then(Value::as_str)
        .unwrap_or("");
    let (token_url, addresses) =
        match crate::plugin_host_guard::validate_public_endpoint(token_url, "token_url").await {
            Ok(endpoint) => endpoint,
            Err((code, message)) => return studio_error(StatusCode::BAD_REQUEST, code, &message),
        };
    let client = match crate::plugin_host_guard::pinned_client_builder(&token_url, &addresses)
        .and_then(|builder| {
            builder
                .timeout(std::time::Duration::from_secs(15))
                .build()
                .map_err(|error| error.to_string())
        }) {
        Ok(client) => client,
        Err(error) => return database_error(error.to_string()),
    };
    let response = match client
        .post(&token_url)
        .form(&[
            ("grant_type", "authorization_code"),
            ("code", code.trim()),
            ("redirect_uri", redirect_uri),
            ("client_id", client_id),
            ("client_secret", client_secret),
            ("code_verifier", verifier),
        ])
        .send()
        .await
    {
        Ok(response) => response,
        Err(error) => {
            return studio_error(
                StatusCode::BAD_GATEWAY,
                "PLUGIN_AUTH_FAILED",
                &format!("The token endpoint could not be reached: {error}"),
            )
        }
    };
    let status = response.status();
    let body: Value = crate::plugin_host_guard::read_limited_bytes(response, 1024 * 1024)
        .await
        .ok()
        .and_then(|bytes| serde_json::from_slice(&bytes).ok())
        .unwrap_or_else(|| json!({}));
    if !status.is_success() {
        return studio_error(
            StatusCode::BAD_GATEWAY,
            if status == StatusCode::UNAUTHORIZED || status == StatusCode::FORBIDDEN {
                "PLUGIN_AUTH_REJECTED"
            } else {
                "PLUGIN_AUTH_FAILED"
            },
            "The token endpoint rejected the authorization code.",
        );
    }
    let refresh_token = body
        .get("refresh_token")
        .and_then(Value::as_str)
        .unwrap_or("");
    if refresh_token.is_empty() {
        return studio_error(
            StatusCode::BAD_REQUEST,
            "PLUGIN_AUTH_INVALID",
            "The provider did not issue a refresh token; offline access is required.",
        );
    }
    let access_token = body
        .get("access_token")
        .and_then(Value::as_str)
        .unwrap_or("");
    let expires_in = body
        .get("expires_in")
        .and_then(Value::as_i64)
        .unwrap_or(3600);
    let token_type = body
        .get("token_type")
        .and_then(Value::as_str)
        .unwrap_or("Bearer");
    let contract = json!({
        "type": "oauth2",
        "grant": "refresh_token",
        "token_url": token_url,
        "client_id": client_id,
        "client_secret": client_secret,
        "scope": scope_value,
        "redirect_uri": redirect_uri,
        "refresh_token": refresh_token,
        "access_token": access_token,
        "access_token_expires_at": (chrono::Utc::now() + chrono::Duration::seconds(expires_in)).to_rfc3339(),
    });
    let sealed = match seal_scope(
        secret,
        "agent-plugin-credential",
        &serde_json::to_string(&contract).unwrap_or_default(),
    ) {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return database_error("Identity pool is not configured.".into());
    };
    let credential_id = uuid::Uuid::new_v4().simple().to_string();
    let now = if state
        .config
        .database_url
        .as_deref()
        .unwrap_or("")
        .starts_with("postgres")
    {
        "NOW()"
    } else {
        "datetime('now')"
    };
    let insert = format!(
        "INSERT INTO core_agentplugincredential (id, tenant_id, created_by_id, name, sealed_value, created_at) \
         VALUES (?, ?, ?, 'OAuth plugin credential', ?, {now})"
    );
    if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((insert).to_string()))
        .bind(&credential_id)
        .bind(tenant_id)
        .bind(user_id)
        .bind(&sealed)
        .execute(pool)
        .await
    {
        return database_error(error.to_string());
    }
    Json(json!({
        "credential": format!("plugin://{credential_id}"),
        "expires_in": expires_in,
        "scope": scope_value,
        "token_type": token_type,
    }))
    .into_response()
}

pub async fn oauth_callback_get(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    axum::extract::Query(params): axum::extract::Query<std::collections::BTreeMap<String, String>>,
) -> Response {
    let code = params.get("code").map(String::as_str).unwrap_or("");
    let encoded_state = params.get("state").map(String::as_str).unwrap_or("");
    complete_oauth(&state, &headers, &tenant_id, code, encoded_state).await
}

pub async fn oauth_callback_post(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let code = payload.get("code").and_then(Value::as_str).unwrap_or("");
    let encoded_state = payload.get("state").and_then(Value::as_str).unwrap_or("");
    complete_oauth(&state, &headers, &tenant_id, code, encoded_state).await
}

/// Re-run discovery for an already published plugin and update its stored
/// manifest when the remote surface changed.
pub async fn discover_published_plugin(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path((tenant_id, plugin_id)): Path<(String, String)>,
) -> Response {
    let user_id = match authorize(&state, &headers, &tenant_id, true).await {
        Ok(id) => id,
        Err(response) => return response,
    };
    let Some(pool) = state.identity_pool.as_ref() else {
        return database_error("Identity pool is not configured.".into());
    };
    let row = match sqlx::query(
        "SELECT plugin_key, version, protocol, endpoint_url, manifest FROM core_agentplugindefinition \
         WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ? LIMIT 1",
    )
    .bind(&plugin_id)
    .bind(&tenant_id)
    .fetch_optional(pool)
    .await
    {
        Ok(Some(row)) => row,
        Ok(None) => return studio_error(StatusCode::NOT_FOUND, "NOT_FOUND", "Not found."),
        Err(error) => return database_error(error.to_string()),
    };
    let endpoint_url: String = row.try_get("endpoint_url").unwrap_or_default();
    let manifest_text: String = row.try_get("manifest").unwrap_or_default();
    let manifest: Value = serde_json::from_str(&manifest_text).unwrap_or_else(|_| json!({}));
    let plugin_type = manifest
        .pointer("/studio/plugin_type")
        .and_then(Value::as_str)
        .unwrap_or("openapi");
    let mut payload = json!({
        "plugin_type": plugin_type,
        "base_url": endpoint_url,
    });
    if let Some(document_url) = manifest
        .pointer("/studio/document_url")
        .and_then(Value::as_str)
    {
        if document_url != "inline://openapi.json" {
            payload["document_url"] = Value::String(document_url.to_string());
        }
    }
    let discovered = match discover(&payload).await {
        Ok(discovered) => discovered,
        Err(response) => return response,
    };
    let schema_fingerprint = fingerprint(&discovered.manifest);
    let previous_fingerprint = fingerprint(&manifest);
    if previous_fingerprint != schema_fingerprint {
        let capabilities: Vec<String> = discovered
            .capabilities
            .iter()
            .filter_map(|entry| {
                entry
                    .get("name")
                    .and_then(Value::as_str)
                    .map(str::to_string)
            })
            .collect();
        let now = if state
            .config
            .database_url
            .as_deref()
            .unwrap_or("")
            .starts_with("postgres")
        {
            "NOW()"
        } else {
            "datetime('now')"
        };
        let update = format!(
            "UPDATE core_agentplugindefinition SET capabilities = ?, manifest = ?, updated_at = {now} \
             WHERE CAST(id AS TEXT) = ? AND CAST(tenant_id AS TEXT) = ?"
        );
        if let Err(error) = sqlx::query(sqlx::AssertSqlSafe((update).to_string()))
            .bind(serde_json::to_string(&capabilities).unwrap_or_else(|_| "[]".into()))
            .bind(serde_json::to_string(&discovered.manifest).unwrap_or_default())
            .bind(&plugin_id)
            .bind(&tenant_id)
            .execute(pool)
            .await
        {
            return database_error(error.to_string());
        }
    }
    let plugin_key: String = row.try_get("plugin_key").unwrap_or_default();
    let version: String = row.try_get("version").unwrap_or_default();
    Json(json!({
        "definition": {
            "id": plugin_id,
            "plugin_key": plugin_key,
            "version": version,
            "protocol": discovered.protocol,
            "endpoint_url": discovered.endpoint_url,
            "capabilities": discovered.capabilities,
        },
        "schema_fingerprint": schema_fingerprint,
        "changed": previous_fingerprint != schema_fingerprint,
        "connection": discovered.connection,
        "updated_by": user_id,
    }))
    .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a2a_card_produces_message_capability() {
        let card = json!({
            "name": "planner",
            "description": "Plans work.",
            "capabilities": {"streaming": true},
            "skills": [{"name": "plan"}, {"name": "review"}]
        });
        let discovered = build_a2a_manifest("https://agent.example", &card).unwrap();
        assert_eq!(discovered.protocol, "a2a");
        assert_eq!(discovered.capabilities.len(), 2);
        assert!(discovered
            .capabilities
            .iter()
            .any(|entry| entry["name"] == "plan" && entry["a2a_skill"] == "plan"));
        assert_eq!(discovered.capabilities[0]["streaming"], true);
        assert_eq!(
            discovered.manifest["a2a"]["discovery"]["skills"],
            json!([
                {"id": "plan", "name": "plan"},
                {"id": "review", "name": "review"}
            ])
        );
    }

    #[tokio::test]
    async fn discovery_headers_support_bearer_and_api_key() {
        let bearer = json!({"auth_type": "bearer", "credential": "token-1"});
        let headers = discovery_headers(&bearer).await.unwrap();
        assert_eq!(
            headers,
            vec![("authorization".into(), "Bearer token-1".into())]
        );

        let api_key = json!({
            "auth_type": "api_key",
            "credential": "abc",
            "auth_config": {"header_name": "X-Custom-Key", "header_prefix": "Token "}
        });
        let headers = discovery_headers(&api_key).await.unwrap();
        assert_eq!(headers, vec![("x-custom-key".into(), "Token abc".into())]);

        let invalid = json!({
            "auth_type": "api_key",
            "credential": "abc",
            "auth_config": {"header_name": "Bad Header"}
        });
        assert!(discovery_headers(&invalid).await.is_err());
        let missing = json!({"auth_type": "bearer"});
        assert!(discovery_headers(&missing).await.is_err());
    }

    #[tokio::test]
    async fn oauth_authorization_code_discovery_is_rejected() {
        let payload = json!({
            "auth_type": "oauth2",
            "credential": "plugin://credential",
        });
        assert!(discovery_headers(&payload).await.is_err());
    }

    #[test]
    fn openai_manifest_pins_model_and_path() {
        let discovered = build_openai_compatible_manifest(
            "https://llm.example",
            "gpt-5",
            "/v1/chat/completions",
        )
        .unwrap();
        assert_eq!(discovered.protocol, "openai_compatible");
        assert_eq!(
            discovered.manifest["openai_compatible"]["model"],
            json!("gpt-5")
        );
        assert_eq!(
            discovered.endpoint_url,
            "https://llm.example/v1/chat/completions"
        );
        assert!(build_openai_compatible_manifest("https://llm.example", " ", "/v1").is_err());
    }
}
