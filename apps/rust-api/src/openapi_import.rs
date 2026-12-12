//! Import an OpenAPI 3 document into the connector plugin manifest shape.
//!
//! Only JSON documents are accepted. The fetch is pinned to the public address
//! resolved during validation, redirects are refused and the body is capped,
//! so a tenant cannot use the importer as an SSRF primitive. Generated
//! operations never copy credential headers from the spec.

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use serde_json::{json, Map, Value};

use crate::proxy::AppState;

const MAX_SPEC_BYTES: usize = 2 * 1024 * 1024;
const MAX_OPERATIONS: usize = 100;
const METHODS: [&str; 5] = ["get", "post", "put", "patch", "delete"];

fn error(status: StatusCode, code: &str, message: impl Into<String>) -> Response {
    (
        status,
        Json(json!({"detail": message.into(), "code": code})),
    )
        .into_response()
}

fn safe_name(raw: &str, method: &str, path: &str) -> String {
    let candidate = if raw.trim().is_empty() {
        format!("{method}.{path}")
    } else {
        raw.trim().to_string()
    };
    let mut name: String = candidate
        .chars()
        .map(|character| {
            let lower = character.to_ascii_lowercase();
            if lower.is_ascii_alphanumeric() || matches!(lower, '.' | '_' | ':' | '-') {
                lower
            } else {
                '.'
            }
        })
        .collect();
    while name.contains("..") {
        name = name.replace("..", ".");
    }
    name = name.trim_matches('.').to_string();
    if !name
        .chars()
        .next()
        .is_some_and(|character| character.is_ascii_alphanumeric())
    {
        name = format!("op.{name}");
    }
    name.chars().take(64).collect()
}

fn merge_parameters(path_item: &Value, operation: &Value) -> Vec<Value> {
    let mut merged = Vec::new();
    if let Some(items) = path_item.get("parameters").and_then(Value::as_array) {
        merged.extend(items.iter().cloned());
    }
    if let Some(items) = operation.get("parameters").and_then(Value::as_array) {
        merged.extend(items.iter().cloned());
    }
    merged
}

fn schema_object(schema: Option<&Value>) -> Value {
    schema
        .filter(|value| value.is_object())
        .cloned()
        .unwrap_or_else(|| json!({"type": "object"}))
}

/// Build the plugin payload from an OpenAPI document.
/// Describe authentication schemes without copying any secret material.
///
/// Only schemes the executor can satisfy through a credential reference are
/// kept: API key in a header or query, HTTP bearer/basic, and OAuth 2.0 flows.
/// Unknown schemes are reported as warnings rather than silently dropped.
fn collect_security_schemes(spec: &Value) -> (Map<String, Value>, Vec<Value>) {
    let mut schemes = Map::new();
    let mut warnings = Vec::new();
    let Some(declared) = spec
        .get("components")
        .and_then(|components| components.get("securitySchemes"))
        .and_then(Value::as_object)
    else {
        return (schemes, warnings);
    };
    for (name, scheme) in declared {
        if name.len() > 100 || schemes.len() >= 20 {
            warnings.push(json!({"scheme": name, "reason": "scheme limit reached"}));
            continue;
        }
        let resolved;
        let scheme = match scheme.get("$ref").and_then(Value::as_str) {
            Some(reference) => {
                let Some(name) = reference.strip_prefix("#/components/securitySchemes/") else {
                    warnings
                        .push(json!({"scheme": name, "reason": "unsupported security reference"}));
                    continue;
                };
                let Some(target) = spec.pointer(&format!("/components/securitySchemes/{name}"))
                else {
                    warnings.push(
                        json!({"scheme": name, "reason": "security reference is unresolved"}),
                    );
                    continue;
                };
                resolved = target.clone();
                resolved.as_object()
            }
            None => scheme.as_object(),
        };
        let Some(scheme) = scheme else {
            continue;
        };
        match scheme.get("type").and_then(Value::as_str) {
            Some("apiKey") => {
                let location = scheme.get("in").and_then(Value::as_str).unwrap_or("");
                let field = scheme.get("name").and_then(Value::as_str).unwrap_or("");
                if !matches!(location, "header" | "query") || field.is_empty() || field.len() > 100
                {
                    warnings.push(
                        json!({"scheme": name, "reason": "api key location or name is invalid"}),
                    );
                    continue;
                }
                schemes.insert(
                    name.clone(),
                    json!({"type": "api_key", "in": location, "name": field}),
                );
            }
            Some("http") => {
                let http_scheme = scheme
                    .get("scheme")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .to_ascii_lowercase();
                if !matches!(http_scheme.as_str(), "bearer" | "basic") {
                    warnings.push(
                        json!({"scheme": name, "reason": "http scheme is not bearer or basic"}),
                    );
                    continue;
                }
                schemes.insert(name.clone(), json!({"type": "http", "scheme": http_scheme}));
            }
            Some("oauth2") => {
                let flows = scheme.get("flows").and_then(Value::as_object);
                let supported: Vec<String> = flows
                    .map(|flows| {
                        flows
                            .keys()
                            .filter(|flow| {
                                matches!(
                                    flow.as_str(),
                                    "authorizationCode"
                                        | "clientCredentials"
                                        | "implicit"
                                        | "password"
                                )
                            })
                            .cloned()
                            .collect()
                    })
                    .unwrap_or_default();
                if supported.is_empty() {
                    warnings.push(json!({"scheme": name, "reason": "no supported oauth2 flow"}));
                    continue;
                }
                schemes.insert(name.clone(), json!({"type": "oauth2", "flows": supported}));
            }
            other => warnings.push(json!({
                "scheme": name,
                "reason": format!("unsupported scheme type {}", other.unwrap_or("unknown")),
            })),
        }
    }
    (schemes, warnings)
}

/// Resolve local `$ref` and `allOf` schema composition for a request body.
///
/// Models cannot follow a JSON pointer into the imported manifest, so a body
/// schema must be self-contained before it becomes a tool schema. Cycles are
/// bounded; an unresolved reference degrades to an open object rather than a
/// schema that incorrectly rejects every payload.
fn describe_multipart_files(schema: &mut Value) {
    let Some(properties) = schema.get_mut("properties").and_then(Value::as_object_mut) else {
        return;
    };
    for property in properties.values_mut() {
        let is_binary = property.get("type").and_then(Value::as_str) == Some("string")
            && property.get("format").and_then(Value::as_str) == Some("binary");
        if is_binary {
            *property = serde_json::json!({
                "type": "object",
                "properties": {
                    "filename": {"type": "string"},
                    "content_type": {"type": "string"},
                    "base64": {"type": "string"}
                },
                "required": ["filename", "base64"]
            });
        }
    }
}

fn resolve_schema(value: &Value, spec: &Value, depth: usize) -> Value {
    if depth >= 8 {
        return json!({"type": "object"});
    }
    let Some(object) = value.as_object() else {
        return value.clone();
    };
    if let Some(reference) = object.get("$ref").and_then(Value::as_str) {
        let Some(name) = reference.strip_prefix("#/components/schemas/") else {
            return json!({"type": "object"});
        };
        let Some(target) = spec.pointer(&format!("/components/schemas/{name}")) else {
            return json!({"type": "object"});
        };
        return resolve_schema(target, spec, depth + 1);
    }
    if let Some(parts) = object.get("allOf").and_then(Value::as_array) {
        let mut merged = serde_json::Map::new();
        merged.insert("type".into(), json!("object"));
        let mut properties = serde_json::Map::new();
        let mut required: Vec<Value> = Vec::new();
        for part in parts {
            let resolved = resolve_schema(part, spec, depth + 1);
            if let Some(items) = resolved.get("properties").and_then(Value::as_object) {
                for (key, schema) in items {
                    properties.insert(key.clone(), schema.clone());
                }
            }
            if let Some(items) = resolved.get("required").and_then(Value::as_array) {
                for item in items {
                    if !required.contains(item) {
                        required.push(item.clone());
                    }
                }
            }
        }
        if !properties.is_empty() {
            merged.insert("properties".into(), Value::Object(properties));
        }
        if !required.is_empty() {
            merged.insert("required".into(), Value::Array(required));
        }
        return Value::Object(merged);
    }
    let mut resolved = object.clone();
    for key in [
        "properties",
        "items",
        "additionalProperties",
        "oneOf",
        "anyOf",
    ] {
        if let Some(child) = object.get(key) {
            let replaced = match child {
                Value::Object(items) => Value::Object(
                    items
                        .iter()
                        .map(|(name, schema)| {
                            (name.clone(), resolve_schema(schema, spec, depth + 1))
                        })
                        .collect(),
                ),
                Value::Array(items) => Value::Array(
                    items
                        .iter()
                        .map(|schema| resolve_schema(schema, spec, depth + 1))
                        .collect(),
                ),
                other => resolve_schema(other, spec, depth + 1),
            };
            resolved.insert(key.into(), replaced);
        }
    }
    Value::Object(resolved)
}

/// Substitute `{name}` server variables with their declared default.
fn expand_server_template(template: &str, spec: &Value) -> String {
    let variables = spec
        .get("servers")
        .and_then(Value::as_array)
        .and_then(|servers| servers.first())
        .and_then(|server| server.get("variables"))
        .and_then(Value::as_object);
    let mut expanded = template.to_string();
    if let Some(variables) = variables {
        for (name, definition) in variables {
            let Some(default) = definition.get("default").and_then(Value::as_str) else {
                continue;
            };
            expanded = expanded.replace(&format!("{{{name}}}"), default);
        }
    }
    expanded
}

/// Resolve a declared server URL against the document address.
///
/// OpenAPI documents routinely use `/v1` or `./api` instead of an absolute
/// host. Those resolve against the spec URL, never against a caller-supplied
/// origin, and the result must still be HTTPS.
fn resolve_base_url(value: &str, source_url: &str) -> Result<String, String> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return Err("The imported base URL is empty.".into());
    }
    if trimmed.contains('{') || trimmed.contains('}') {
        return Err("The imported base URL has an unresolved server variable.".into());
    }
    let absolute = if trimmed.starts_with("https://") || trimmed.starts_with("http://") {
        url::Url::parse(trimmed).map_err(|_| "The imported base URL is invalid.".to_string())?
    } else {
        let source = url::Url::parse(source_url)
            .map_err(|_| "OpenAPI source URL is invalid.".to_string())?;
        source
            .join(trimmed)
            .map_err(|_| "The imported base URL is invalid.".to_string())?
    };
    if absolute.scheme() != "https" {
        return Err("The imported base URL must be HTTPS.".into());
    }
    if absolute.host_str().is_none()
        || !absolute.username().is_empty()
        || absolute.password().is_some()
    {
        return Err("The imported base URL cannot embed credentials.".into());
    }
    if absolute.query().is_some() || absolute.fragment().is_some() {
        return Err("The imported base URL cannot contain a query or fragment.".into());
    }
    Ok(absolute.as_str().trim_end_matches('/').to_string())
}

fn operation_security(operation: &Map<String, Value>, global: Option<&Value>) -> Vec<String> {
    let declared = operation
        .get("security")
        .or(global)
        .and_then(Value::as_array);
    let mut names = Vec::new();
    if let Some(declared) = declared {
        for requirement in declared {
            let Some(requirement) = requirement.as_object() else {
                continue;
            };
            for name in requirement.keys() {
                if !names.contains(name) && names.len() < 8 {
                    names.push(name.clone());
                }
            }
        }
    }
    names
}

pub fn build_plugin(spec: &Value, source_url: &str, overrides: &Value) -> Result<Value, String> {
    let Some(paths) = spec.get("paths").and_then(Value::as_object) else {
        return Err("OpenAPI document has no paths object.".into());
    };
    let declared = overrides
        .get("base_url")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            spec.get("servers")
                .and_then(Value::as_array)
                .and_then(|servers| servers.first())
                .and_then(|server| server.get("url"))
                .and_then(Value::as_str)
                .map(|template| expand_server_template(template, spec))
        });
    let base_url = match declared {
        Some(value) => resolve_base_url(&value, source_url)?,
        None => {
            let parsed = url::Url::parse(source_url)
                .map_err(|_| "OpenAPI source URL is invalid.".to_string())?;
            parsed.origin().ascii_serialization()
        }
    };
    if !base_url.starts_with("https://") {
        return Err("The imported base URL must be HTTPS.".to_string());
    }
    let title = spec
        .get("info")
        .and_then(|info| info.get("title"))
        .and_then(Value::as_str)
        .unwrap_or("Imported connector");
    let description = spec
        .get("info")
        .and_then(|info| info.get("description"))
        .and_then(Value::as_str)
        .unwrap_or("");
    let (security_schemes, security_warnings) = collect_security_schemes(spec);
    let global_security = spec.get("security");
    let mut operations = Map::new();
    let mut definitions = Vec::new();
    let mut names = BTreeMap::new();
    for (path, path_item) in paths {
        if !path.starts_with('/') || path.starts_with("//") || path.len() > 500 {
            continue;
        }
        let Some(item) = path_item.as_object() else {
            continue;
        };
        for method in METHODS {
            let Some(operation) = item.get(method).and_then(Value::as_object) else {
                continue;
            };
            if operations.len() >= MAX_OPERATIONS {
                return Err(format!(
                    "OpenAPI document exceeds {MAX_OPERATIONS} operations."
                ));
            }
            let operation_id = operation
                .get("operationId")
                .and_then(Value::as_str)
                .unwrap_or("");
            let name = safe_name(operation_id, method, path);
            let occurrence = names.get(&name).copied().unwrap_or(0);
            names.insert(name.clone(), occurrence + 1);
            let capability = if occurrence == 0 {
                name.clone()
            } else {
                format!("{}.{}", name, occurrence + 1)
            };
            let mut input_properties = Map::new();
            let mut required = Vec::new();
            let mut path_params = Map::new();
            let mut query_params = Map::new();
            for parameter in merge_parameters(path_item, &Value::Object(operation.clone())) {
                let Some(parameter) = parameter.as_object() else {
                    continue;
                };
                if parameter.get("in").and_then(Value::as_str) == Some("header") {
                    continue;
                }
                let Some(parameter_name) =
                    parameter.get("name").and_then(Value::as_str).map(str::trim)
                else {
                    continue;
                };
                if parameter_name.is_empty() || parameter_name.len() > 100 {
                    continue;
                }
                let schema = schema_object(parameter.get("schema"));
                input_properties.insert(parameter_name.to_string(), schema);
                if parameter
                    .get("required")
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    required.push(Value::String(parameter_name.to_string()));
                }
                if parameter.get("in").and_then(Value::as_str) == Some("path") {
                    path_params.insert(
                        parameter_name.to_string(),
                        Value::String(parameter_name.to_string()),
                    );
                } else if parameter.get("in").and_then(Value::as_str) == Some("query") {
                    query_params.insert(
                        parameter_name.to_string(),
                        Value::String(parameter_name.to_string()),
                    );
                }
            }
            let mut body_param = None;
            let mut body_encoding = None;
            let content = operation
                .get("requestBody")
                .and_then(|value| value.get("content"));
            if let Some((media_type, body)) = content.and_then(|content| {
                [
                    "application/json",
                    "application/x-www-form-urlencoded",
                    "multipart/form-data",
                ]
                .iter()
                .find_map(|media_type| {
                    content
                        .get(*media_type)
                        .and_then(|value| value.get("schema"))
                        .filter(|value| value.is_object())
                        .map(|schema| (*media_type, schema))
                })
            }) {
                if media_type == "application/x-www-form-urlencoded" {
                    body_encoding = Some("form");
                } else if media_type == "multipart/form-data" {
                    body_encoding = Some("multipart");
                }
                let mut resolved = resolve_schema(body, spec, 0);
                if body_encoding == Some("multipart") {
                    describe_multipart_files(&mut resolved);
                }
                input_properties.insert("body".into(), resolved);
                if operation
                    .get("requestBody")
                    .and_then(|value| value.get("required"))
                    .and_then(Value::as_bool)
                    .unwrap_or(false)
                {
                    required.push(Value::String("body".into()));
                }
                body_param = Some("body");
            }
            let risk = match method {
                "get" => "low",
                "delete" => "high",
                _ => "medium",
            };
            let declared_security = operation.get("security").cloned();
            let summary = operation
                .get("summary")
                .and_then(Value::as_str)
                .or_else(|| operation.get("description").and_then(Value::as_str))
                .unwrap_or(capability.as_str());
            let mut operation = Map::new();
            operation.insert("method".into(), json!(method.to_ascii_uppercase()));
            operation.insert("path".into(), json!(path));
            if let Some(security) = declared_security {
                operation.insert("security".into(), security);
            }
            if !path_params.is_empty() {
                operation.insert("path_params".into(), Value::Object(path_params));
            }
            if !query_params.is_empty() {
                operation.insert("query_params".into(), Value::Object(query_params));
            }
            if let Some(body_param) = body_param {
                operation.insert("body_param".into(), json!(body_param));
            }
            if let Some(body_encoding) = body_encoding {
                operation.insert("body_encoding".into(), json!(body_encoding));
            }
            let required_schemes: Vec<String> = operation_security(&operation, global_security)
                .into_iter()
                .filter(|name| security_schemes.contains_key(name))
                .collect();
            if !required_schemes.is_empty() {
                operation.insert("security_schemes".into(), json!(required_schemes));
            }
            operations.insert(capability.clone(), Value::Object(operation));
            let input_schema = json!({
                "type": "object",
                "properties": input_properties,
                "required": required,
                "additionalProperties": false,
            });
            definitions.push(json!({
                "name": capability,
                "description": summary.chars().take(500).collect::<String>(),
                "risk_level": risk,
                "input_schema": input_schema,
            }));
        }
    }
    if operations.is_empty() {
        return Err("OpenAPI document has no supported operations.".into());
    }
    let plugin_key = overrides
        .get("plugin_key")
        .and_then(Value::as_str)
        .unwrap_or("openapi-import");
    let name = overrides
        .get("name")
        .and_then(Value::as_str)
        .unwrap_or(title);
    let manifest = json!({
        "generated_from": "openapi",
        "http": {"base_url": base_url.trim_end_matches('/'), "operations": operations},
        "capabilities": definitions,
        "security": {"schemes": Value::Object(security_schemes.clone()), "warnings": security_warnings},
    });
    Ok(json!({
        "plugin_key": plugin_key,
        "name": name,
        "description": description.chars().take(4000).collect::<String>(),
        "version": overrides.get("version").and_then(Value::as_str).unwrap_or("1.0.0"),
        "protocol": "http_json",
        "endpoint_url": base_url.trim_end_matches('/'),
        "capabilities": definitions.iter().filter_map(|definition| definition.get("name").and_then(Value::as_str)).collect::<Vec<_>>(),
        "manifest": manifest,
        "operation_count": definitions.len(),
    }))
}

#[allow(clippy::result_large_err)]
// axum handlers return Response directly; boxing would add an allocation to every error path.
async fn fetch_spec(url: &str) -> Result<Value, Response> {
    let (url, addresses) = crate::plugin_host_guard::validate_public_endpoint(url, "url")
        .await
        .map_err(|(code, message)| error(StatusCode::BAD_REQUEST, code, message))?;
    let client = crate::plugin_host_guard::pinned_client_builder(&url, &addresses)
        .map_err(|message| error(StatusCode::BAD_GATEWAY, "OPENAPI_FETCH_FAILED", message))?
        .timeout(std::time::Duration::from_secs(15))
        .build()
        .map_err(|cause| {
            error(
                StatusCode::BAD_GATEWAY,
                "OPENAPI_FETCH_FAILED",
                cause.to_string(),
            )
        })?;
    let response = client.get(&url).send().await.map_err(|cause| {
        error(
            StatusCode::BAD_GATEWAY,
            "OPENAPI_FETCH_FAILED",
            cause.to_string(),
        )
    })?;
    if !response.status().is_success() {
        return Err(error(
            StatusCode::BAD_GATEWAY,
            "OPENAPI_FETCH_FAILED",
            format!("OpenAPI document returned HTTP {}.", response.status()),
        ));
    }
    let bytes = crate::plugin_host_guard::read_limited_bytes(response, MAX_SPEC_BYTES)
        .await
        .map_err(|cause| error(StatusCode::BAD_GATEWAY, "OPENAPI_TOO_LARGE", cause))?;
    parse_spec(&bytes).map_err(|cause| {
        error(
            StatusCode::BAD_REQUEST,
            "OPENAPI_INVALID",
            format!("OpenAPI 3 document is neither valid JSON nor YAML: {cause}"),
        )
    })
}

fn parse_spec(bytes: &[u8]) -> Result<Value, String> {
    if let Ok(value) = serde_json::from_slice::<Value>(bytes) {
        if value.is_object() {
            return Ok(value);
        }
        return Err("the document root must be an object".to_string());
    }
    let value: Value = serde_yaml::from_slice(bytes).map_err(|cause| cause.to_string())?;
    if value.is_object() {
        Ok(value)
    } else {
        Err("the document root must be an object".to_string())
    }
}

/// `POST /api/v1/tenants/{tenant_id}/plugins/openapi-import/`
pub async fn import_openapi(
    State(state): State<AppState>,
    headers: HeaderMap,
    Path(tenant_id): Path<String>,
    Json(payload): Json<Value>,
) -> Response {
    let Some(url) = payload.get("url").and_then(Value::as_str).map(str::trim) else {
        return error(
            StatusCode::BAD_REQUEST,
            "OPENAPI_URL_REQUIRED",
            "url is required.",
        );
    };
    let spec = match fetch_spec(url).await {
        Ok(spec) => spec,
        Err(response) => return response,
    };
    let plugin = match build_plugin(&spec, url, &payload) {
        Ok(plugin) => plugin,
        Err(message) => return error(StatusCode::BAD_REQUEST, "OPENAPI_INVALID", message),
    };
    let payload = {
        let mut object = plugin.as_object().cloned().unwrap_or_default();
        object.remove("operation_count");
        Value::Object(object)
    };
    crate::plugin_api::create_plugin(State(state), headers, Path(tenant_id), Json(payload)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_yaml_openapi_and_rejects_non_objects() {
        let yaml = b"openapi: '3.0.0'\ninfo:\n  title: Orders\npaths:\n  /orders:\n    get:\n      operationId: listOrders\n";
        let parsed = parse_spec(yaml).unwrap();
        assert_eq!(parsed["openapi"], "3.0.0");
        assert_eq!(
            parsed["paths"]["/orders"]["get"]["operationId"],
            "listOrders"
        );
        assert!(parse_spec(b"- just\n- a list\n").is_err());
        assert!(parse_spec(b"{broken").is_err());
    }

    #[test]
    fn generates_operations_paths_queries_and_bodies() {
        let spec = json!({
            "openapi": "3.0.0",
            "info": {"title": "Orders", "description": "Order API"},
            "servers": [{"url": "https://api.example.com/v1"}],
            "security": [{"apiKeyAuth": []}],
            "components": {"securitySchemes": {
                "apiKeyAuth": {"type": "apiKey", "in": "header", "name": "X-Api-Key"},
                "bearerAuth": {"type": "http", "scheme": "bearer"},
                "openId": {"type": "openIdConnect", "openIdConnectUrl": "https://example.com/.well-known"}
            }},
            "paths": {
                "/orders/{order_id}": {
                    "parameters": [{"name": "order_id", "in": "path", "required": true, "schema": {"type": "string"}}],
                    "get": {"operationId": "getOrder", "summary": "Read one order", "parameters": [{"name": "expand", "in": "query", "schema": {"type": "string"}}]},
                    "delete": {"operationId": "deleteOrder"}
                },
                "/orders": {
                    "post": {"operationId": "createOrder", "requestBody": {"required": true, "content": {"application/json": {"schema": {"type": "object", "properties": {"item": {"type": "string"}}}}}}}
                }
            }
        });
        let plugin =
            build_plugin(&spec, "https://api.example.com/openapi.json", &json!({})).unwrap();
        assert_eq!(plugin["operation_count"], 3);
        assert_eq!(
            plugin["manifest"]["http"]["base_url"],
            "https://api.example.com/v1"
        );
        let operations = &plugin["manifest"]["http"]["operations"];
        assert_eq!(operations["getorder"]["path"], "/orders/{order_id}");
        assert_eq!(
            operations["getorder"]["path_params"]["order_id"],
            "order_id"
        );
        assert_eq!(operations["getorder"]["query_params"]["expand"], "expand");
        assert_eq!(operations["createorder"]["body_param"], "body");
        assert_eq!(
            operations["getorder"]["security_schemes"],
            json!(["apiKeyAuth"])
        );
        assert_eq!(
            plugin["manifest"]["security"]["schemes"]["apiKeyAuth"]["name"],
            "X-Api-Key"
        );
        assert_eq!(
            plugin["manifest"]["security"]["warnings"][0]["scheme"],
            "openId"
        );
        let definitions = plugin["manifest"]["capabilities"].as_array().unwrap();
        let read = definitions
            .iter()
            .find(|definition| definition["name"] == "getorder")
            .unwrap();
        assert_eq!(read["risk_level"], "low");
        let remove = definitions
            .iter()
            .find(|definition| definition["name"] == "deleteorder")
            .unwrap();
        assert_eq!(remove["risk_level"], "high");
    }

    #[test]
    fn relative_server_urls_resolve_against_the_document() {
        assert_eq!(
            resolve_base_url("/v1", "https://api.example.com/spec/openapi.json").unwrap(),
            "https://api.example.com/v1"
        );
        assert_eq!(
            resolve_base_url("./v1", "https://api.example.com/spec/openapi.json").unwrap(),
            "https://api.example.com/spec/v1"
        );
        assert!(resolve_base_url("/v1", "http://api.example.com/openapi.json").is_err());
        assert!(resolve_base_url("https://", "https://api.example.com/openapi.json").is_err());
        assert!(resolve_base_url(
            "https://u:p@api.example.com/v1",
            "https://api.example.com/o.json"
        )
        .is_err());
        assert!(resolve_base_url("/v1?x=1", "https://api.example.com/o.json").is_err());
    }

    #[test]
    fn server_variables_use_declared_defaults() {
        let spec = serde_json::json!({
            "servers": [{
                "url": "https://{region}.example.com/{version}",
                "variables": {
                    "region": {"default": "eu"},
                    "version": {"default": "v2"}
                }
            }]
        });
        assert_eq!(
            expand_server_template("https://{region}.example.com/{version}", &spec),
            "https://eu.example.com/v2"
        );
        let unresolved = serde_json::json!({
            "servers": [{"url": "https://{region}.example.com"}]
        });
        assert_eq!(
            expand_server_template("https://{region}.example.com", &unresolved),
            "https://{region}.example.com"
        );
    }

    #[test]
    fn form_request_bodies_are_marked_for_form_encoding() {
        let spec = serde_json::json!({
            "openapi": "3.0.0",
            "info": {"title": "Forms", "version": "1.0.0"},
            "servers": [{"url": "https://forms.example.com"}],
            "paths": {
                "/login": {
                    "post": {
                        "operationId": "login",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "application/x-www-form-urlencoded": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {"user": {"type": "string"}}
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let plugin =
            build_plugin(&spec, "https://forms.example.com/openapi.json", &json!({})).unwrap();
        let operation = plugin["manifest"]["http"]["operations"]
            .as_object()
            .and_then(|operations| operations.values().next())
            .expect("one imported operation");
        assert_eq!(operation["body_param"], "body");
        assert_eq!(operation["body_encoding"], "form");
    }

    #[test]
    fn multipart_request_bodies_are_marked_for_multipart_encoding() {
        let spec = serde_json::json!({
            "openapi": "3.0.0",
            "info": {"title": "Uploads", "version": "1.0.0"},
            "servers": [{"url": "https://upload.example.com"}],
            "paths": {
                "/notes": {
                    "post": {
                        "operationId": "createNote",
                        "requestBody": {
                            "content": {
                                "multipart/form-data": {
                                    "schema": {
                                        "type": "object",
                                        "properties": {
                                            "title": {"type": "string"},
                                            "body": {"type": "string"},
                                            "attachment": {"type": "string", "format": "binary"}
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
        });
        let plugin =
            build_plugin(&spec, "https://upload.example.com/openapi.json", &json!({})).unwrap();
        let operation = plugin["manifest"]["http"]["operations"]
            .as_object()
            .and_then(|operations| operations.values().next())
            .expect("one imported operation");
        assert_eq!(operation["body_param"], "body");
        assert_eq!(operation["body_encoding"], "multipart");
        let capability = plugin["manifest"]["capabilities"]
            .as_array()
            .and_then(|items| items.first())
            .expect("one capability");
        let attachment =
            &capability["input_schema"]["properties"]["body"]["properties"]["attachment"];
        assert_eq!(attachment["type"], "object");
        assert_eq!(attachment["properties"]["filename"]["type"], "string");
        assert_eq!(attachment["required"][1], "base64");
    }

    #[test]
    fn referenced_and_composed_body_schemas_become_self_contained() {
        let spec = serde_json::json!({
            "openapi": "3.0.0",
            "info": {"title": "Refs", "version": "1.0.0"},
            "servers": [{"url": "https://refs.example.com"}],
            "components": {
                "schemas": {
                    "Base": {"type": "object", "properties": {"id": {"type": "string"}}, "required": ["id"]},
                    "Order": {
                        "allOf": [
                            {"$ref": "#/components/schemas/Base"},
                            {"type": "object", "properties": {"item": {"type": "string"}}, "required": ["item"]}
                        ]
                    }
                }
            },
            "paths": {
                "/orders": {
                    "post": {
                        "operationId": "createOrderRef",
                        "requestBody": {
                            "required": true,
                            "content": {
                                "application/json": {
                                    "schema": {"$ref": "#/components/schemas/Order"}
                                }
                            }
                        }
                    }
                }
            }
        });
        let plugin =
            build_plugin(&spec, "https://refs.example.com/openapi.json", &json!({})).unwrap();
        let capability = plugin["manifest"]["capabilities"]
            .as_array()
            .and_then(|items| items.first())
            .expect("one capability");
        let body = &capability["input_schema"]["properties"]["body"];
        assert_eq!(body["properties"]["id"]["type"], "string");
        assert_eq!(body["properties"]["item"]["type"], "string");
        assert_eq!(body["required"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn referenced_security_schemes_are_described() {
        let spec = serde_json::json!({
            "openapi": "3.0.0",
            "info": {"title": "Auth", "version": "1.0.0"},
            "servers": [{"url": "https://auth.example.com"}],
            "components": {
                "securitySchemes": {
                    "Shared": {"type": "http", "scheme": "bearer"},
                    "Alias": {"$ref": "#/components/securitySchemes/Shared"}
                }
            },
            "paths": {
                "/me": {
                    "get": {
                        "operationId": "me",
                        "security": [{"Alias": []}]
                    }
                }
            }
        });
        let plugin =
            build_plugin(&spec, "https://auth.example.com/openapi.json", &json!({})).unwrap();
        assert_eq!(
            plugin["manifest"]["security"]["schemes"]["Alias"]["type"],
            "http"
        );
        let operation = plugin["manifest"]["http"]["operations"]
            .as_object()
            .and_then(|items| items.values().next())
            .expect("one operation");
        assert_eq!(operation["security_schemes"][0], "Alias");
        assert!(plugin["manifest"]["security"]["warnings"]
            .as_array()
            .unwrap()
            .is_empty());
    }
}
