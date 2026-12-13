//! Protocol adapters for marketplace plugins beyond plain `http_json`.
//!
//! Each adapter receives already-resolved authentication headers, the stored
//! endpoint and the capability definition, and normalizes the remote answer
//! into the same `{text}` / `{data}` contract the capability router expects.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use serde_json::{json, Value};
use sha2::{Digest, Sha256};

#[derive(Debug)]
pub struct ProtocolFault {
    pub code: &'static str,
    pub message: String,
}

impl ProtocolFault {
    fn new(code: &'static str, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }

    fn invocation(message: impl Into<String>) -> Self {
        Self::new("CAPABILITY_INVOCATION_FAILED", message)
    }

    fn upstream(message: impl Into<String>) -> Self {
        Self::new("CAPABILITY_UPSTREAM_ERROR", message)
    }

    fn config(message: impl Into<String>) -> Self {
        Self::new("CAPABILITY_CONFIG_INVALID", message)
    }
}

fn status_fault(status: u16, label: &str) -> ProtocolFault {
    if (300..400).contains(&status) {
        ProtocolFault::new(
            "CAPABILITY_UPSTREAM_UNREACHABLE",
            format!("Upstream redirects are not allowed ({label})."),
        )
    } else if (400..500).contains(&status) {
        ProtocolFault::new(
            "CAPABILITY_UPSTREAM_CLIENT_ERROR",
            format!("{label} failed with status {status}."),
        )
    } else if (500..600).contains(&status) {
        ProtocolFault::new(
            "CAPABILITY_UPSTREAM_SERVER_ERROR",
            format!("{label} failed with status {status}."),
        )
    } else {
        ProtocolFault::new(
            "CAPABILITY_UPSTREAM_INVALID_RESPONSE",
            format!("{label} returned status {status}."),
        )
    }
}

/// A dropped SSE stream can only be replayed automatically for read-only
/// JSON-RPC methods. Re-posting `tools/call` after a disconnect could execute a
/// mutating tool twice, so those calls fail closed instead of resuming.
fn mcp_request_is_resumable(payload: &Value) -> bool {
    matches!(
        payload.get("method").and_then(Value::as_str),
        Some("initialize" | "ping" | "tools/list" | "resources/list" | "prompts/list")
    )
}

async fn post_json(
    endpoint: &str,
    headers: &[(String, String)],
    payload: &Value,
    timeout: u64,
    label: &str,
) -> Result<(u16, Option<String>, Value), ProtocolFault> {
    // Debug builds used to skip the guard entirely, so any externally reachable
    // debug binary could be pointed at loopback or cloud metadata addresses.
    // Private endpoints now require an explicit opt-in for local development.
    let private_plugin_endpoints = std::env::var("AI_AGENT_STACK_ALLOW_PRIVATE_PLUGIN_ENDPOINTS")
        .is_ok_and(|value| matches!(value.trim(), "1" | "true" | "yes"));
    let (endpoint, addresses) = if private_plugin_endpoints {
        (endpoint.to_string(), Vec::new())
    } else {
        crate::plugin_host_guard::validate_public_endpoint(endpoint, "endpoint")
            .await
            .map_err(|(code, message)| ProtocolFault::new(code, message))?
    };
    let builder = if private_plugin_endpoints {
        reqwest::Client::builder()
            .timeout(Duration::from_secs(timeout.clamp(1, 300)))
            .redirect(reqwest::redirect::Policy::none())
            .no_proxy()
    } else {
        crate::plugin_host_guard::pinned_client_builder(&endpoint, &addresses)
            .map_err(ProtocolFault::config)?
            .timeout(Duration::from_secs(timeout.clamp(1, 300)))
    };
    let client = builder
        .build()
        .map_err(|error| ProtocolFault::config(error.to_string()))?;
    let mut session: Option<String> = None;
    let mut last_event_id: Option<String> = None;
    let mut resume_attempts = 0_usize;
    loop {
        let mut request = client
            .post(&endpoint)
            .header("Content-Type", "application/json")
            .json(payload);
        for (name, value) in headers {
            if !matches!(
                name.to_ascii_lowercase().as_str(),
                "content-type" | "content-length"
            ) {
                request = request.header(name, value);
            }
        }
        if let Some(event_id) = last_event_id.as_deref() {
            request = request.header("Last-Event-ID", event_id);
        }
        if let Some(session_id) = session.as_deref() {
            request = request.header("Mcp-Session-Id", session_id);
        }
        let response = request.send().await.map_err(|error| {
            if error.is_timeout() {
                ProtocolFault::new("CAPABILITY_TIMEOUT", format!("{label} timed out."))
            } else {
                ProtocolFault::new(
                    "CAPABILITY_UPSTREAM_UNREACHABLE",
                    format!("{label} is unreachable."),
                )
            }
        })?;
        let status = response.status().as_u16();
        if session.is_none() {
            session = response
                .headers()
                .get("mcp-session-id")
                .and_then(|value| value.to_str().ok())
                .map(str::trim)
                .filter(|value| !value.is_empty() && value.len() <= 256)
                .map(str::to_string);
        }
        let content_type = response
            .headers()
            .get("content-type")
            .and_then(|value| value.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        if content_type.contains("text/event-stream") {
            let (bytes, discovered_event_id) = read_sse_bytes(response, label).await?;
            if !(200..300).contains(&status) {
                return Err(status_fault(status, label));
            }
            if matches!(status, 202 | 204) || bytes.iter().all(u8::is_ascii_whitespace) {
                return Ok((status, session, Value::Null));
            }
            if let Some(payload) = sse_payload(&bytes) {
                return Ok((status, session, payload));
            }
            let resume_from = discovered_event_id.or_else(|| last_event_id.clone());
            if let Some(event_id) = resume_from {
                if !mcp_request_is_resumable(payload) {
                    return Err(ProtocolFault::new(
                        "CAPABILITY_UPSTREAM_ERROR",
                        format!("{label} event stream ended before a JSON-RPC response; mutating requests are not replayed automatically."),
                    ));
                }
                if resume_attempts >= MCP_SSE_RESUME_ATTEMPTS {
                    return Err(ProtocolFault::new(
                        "CAPABILITY_UPSTREAM_ERROR",
                        format!("{label} event stream ended before a JSON-RPC response after {resume_attempts} resume attempts."),
                    ));
                }
                resume_attempts += 1;
                last_event_id = Some(event_id);
                continue;
            }
            return Err(ProtocolFault::new(
                "CAPABILITY_UPSTREAM_INVALID_RESPONSE",
                format!("{label} returned an empty event stream."),
            ));
        }
        let bytes = crate::plugin_host_guard::read_limited_bytes(response, 16 * 1024 * 1024)
            .await
            .map_err(|error| {
                ProtocolFault::new(
                    "CAPABILITY_UPSTREAM_INVALID_RESPONSE",
                    format!("{label} response rejected: {error}"),
                )
            })?;
        if !(200..300).contains(&status) {
            return Err(status_fault(status, label));
        }
        if matches!(status, 202 | 204) || bytes.iter().all(u8::is_ascii_whitespace) {
            return Ok((status, session, Value::Null));
        }
        let payload = serde_json::from_slice(&bytes).map_err(|_| {
            ProtocolFault::new(
                "CAPABILITY_UPSTREAM_INVALID_RESPONSE",
                format!("{label} response is not JSON."),
            )
        })?;
        return Ok((status, session, payload));
    }
}

const MCP_SSE_RESUME_ATTEMPTS: usize = 2;

fn sse_last_event_id(bytes: &[u8]) -> Option<String> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut last = None;
    for line in text.lines() {
        let Some(value) = line.strip_prefix("id:") else {
            continue;
        };
        let value = value.trim();
        if !value.is_empty()
            && value.len() <= 256
            && value.chars().all(|character| character.is_ascii_graphic())
        {
            last = Some(value.to_string());
        }
    }
    last
}

/// Read an SSE body incrementally so a dropped connection can still yield the
/// last event id. A read error before any id is a hard failure; after an id it
/// returns the collected bytes and lets the caller reconnect with
/// `Last-Event-ID` instead of losing the response.
async fn read_sse_bytes(
    mut response: reqwest::Response,
    label: &str,
) -> Result<(Vec<u8>, Option<String>), ProtocolFault> {
    let mut bytes = Vec::new();
    let mut last_event_id = None;
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) => {
                if bytes.len() + chunk.len() > 16 * 1024 * 1024 {
                    return Err(ProtocolFault::new(
                        "CAPABILITY_UPSTREAM_INVALID_RESPONSE",
                        format!("{label} event stream exceeded the 16 MiB limit."),
                    ));
                }
                bytes.extend_from_slice(&chunk);
                if let Some(id) = sse_last_event_id(&bytes) {
                    last_event_id = Some(id);
                }
            }
            Ok(None) => break,
            Err(_) => break,
        }
    }
    Ok((bytes, last_event_id))
}

/// MCP streamable-HTTP sessions live on the server, so a per-process pool lets
/// later calls skip the two-message handshake without ever sharing a session
/// between different endpoints or credential sets. Keys are hashes and the
/// cached value is only the server-issued session id.
struct CachedMcpSession {
    session: String,
    expires: Instant,
}

const MCP_SESSION_POOL_MAX: usize = 64;

fn mcp_session_pool() -> &'static Mutex<HashMap<String, CachedMcpSession>> {
    static POOL: OnceLock<Mutex<HashMap<String, CachedMcpSession>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

fn mcp_session_ttl() -> Option<Duration> {
    let seconds = std::env::var("MCP_SESSION_POOL_TTL_SECONDS")
        .ok()
        .and_then(|value| value.trim().parse::<u64>().ok())
        .unwrap_or(120)
        .min(600);
    (seconds > 0).then(|| Duration::from_secs(seconds))
}

fn mcp_session_key(scope: &str, endpoint: &str, headers: &[(String, String)]) -> String {
    let mut identity = headers
        .iter()
        .filter(|(name, _)| {
            !matches!(
                name.to_ascii_lowercase().as_str(),
                "accept" | "content-type" | "content-length"
            )
        })
        .map(|(name, value)| (name.to_ascii_lowercase(), value.clone()))
        .collect::<Vec<_>>();
    identity.sort();
    let mut hasher = Sha256::new();
    hasher.update(scope.as_bytes());
    hasher.update([0]);
    hasher.update(endpoint.as_bytes());
    for (name, value) in identity {
        hasher.update([0]);
        hasher.update(name.as_bytes());
        hasher.update([0]);
        hasher.update(value.as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Operational snapshot for the system overview. It never exposes a session
/// id, credential or cache key.
pub fn mcp_session_pool_status() -> serde_json::Value {
    let ttl = mcp_session_ttl();
    let entries = mcp_session_pool()
        .lock()
        .map(|mut pool| {
            let now = Instant::now();
            pool.retain(|_, entry| entry.expires > now);
            pool.len()
        })
        .unwrap_or(0);
    json!({
        "enabled": ttl.is_some(),
        "ttl_seconds": ttl.map(|value| value.as_secs()).unwrap_or(0),
        "entries": entries,
        "capacity": MCP_SESSION_POOL_MAX,
    })
}

fn cached_mcp_session(key: &str) -> Option<String> {
    let mut pool = mcp_session_pool().lock().ok()?;
    match pool.get(key) {
        Some(entry) if entry.expires > Instant::now() => Some(entry.session.clone()),
        Some(_) => {
            pool.remove(key);
            None
        }
        None => None,
    }
}

fn remember_mcp_session(key: &str, session: &str) {
    let Some(ttl) = mcp_session_ttl() else {
        return;
    };
    let Ok(mut pool) = mcp_session_pool().lock() else {
        return;
    };
    let now = Instant::now();
    pool.retain(|_, entry| entry.expires > now);
    if pool.len() >= MCP_SESSION_POOL_MAX && !pool.contains_key(key) {
        if let Some(oldest) = pool
            .iter()
            .min_by_key(|(_, entry)| entry.expires)
            .map(|(key, _)| key.clone())
        {
            pool.remove(&oldest);
        }
    }
    pool.insert(
        key.to_string(),
        CachedMcpSession {
            session: session.to_string(),
            expires: now + ttl,
        },
    );
}

fn forget_mcp_session(key: &str) {
    if let Ok(mut pool) = mcp_session_pool().lock() {
        pool.remove(key);
    }
}

fn usable_session(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 256
        && value.chars().all(|character| character.is_ascii_graphic())
}

async fn open_mcp_session(
    endpoint: &str,
    headers: &[(String, String)],
    timeout: u64,
) -> Result<Option<String>, ProtocolFault> {
    let (_, session) = rpc_call(
        endpoint,
        headers,
        "initialize",
        json!({
            "protocolVersion": "2025-03-26",
            "capabilities": {},
            "clientInfo": {"name": "ai-agent-stack", "version": "1.0.0"}
        }),
        timeout,
        None,
    )
    .await?;
    let session = session.filter(|value| usable_session(value));
    let mut notification_headers = headers.to_vec();
    notification_headers.push((
        "Accept".to_string(),
        "application/json, text/event-stream".to_string(),
    ));
    if let Some(session) = session.as_deref() {
        notification_headers.push(("Mcp-Session-Id".to_string(), session.to_string()));
    }
    let _ = post_json(
        endpoint,
        &notification_headers,
        &json!({"jsonrpc": "2.0", "method": "notifications/initialized"}),
        timeout,
        "MCP endpoint",
    )
    .await;
    Ok(session)
}

fn sse_payload(bytes: &[u8]) -> Option<Value> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut last = None;
    for line in text.lines() {
        let Some(data) = line.strip_prefix("data:") else {
            continue;
        };
        let data = data.trim();
        if data.is_empty() || data == "[DONE]" {
            continue;
        }
        if let Ok(value) = serde_json::from_str::<Value>(data) {
            last = Some(value);
        }
    }
    last
}

fn content_text(content: &Value) -> Option<String> {
    let items = content.as_array()?;
    let mut texts = Vec::new();
    for item in items {
        if let Some(text) = item.get("text").and_then(Value::as_str) {
            texts.push(text.to_string());
        }
    }
    Some(texts.join("\n"))
}

fn a2a_result_text(result: &Value) -> Option<String> {
    if let Some(text) = result.get("text").and_then(Value::as_str) {
        return Some(text.to_string());
    }
    if let Some(parts) = result
        .pointer("/status/message/parts")
        .and_then(Value::as_array)
    {
        let texts = parts
            .iter()
            .filter_map(|part| part.get("text").and_then(Value::as_str))
            .collect::<Vec<_>>();
        if !texts.is_empty() {
            return Some(texts.join("\n"));
        }
    }
    if let Some(artifacts) = result.get("artifacts").and_then(Value::as_array) {
        let mut texts = Vec::new();
        for artifact in artifacts {
            if let Some(parts) = artifact.get("parts").and_then(Value::as_array) {
                for part in parts {
                    if let Some(text) = part.get("text").and_then(Value::as_str) {
                        texts.push(text.to_string());
                    }
                }
            }
        }
        if !texts.is_empty() {
            return Some(texts.join("\n"));
        }
    }
    None
}

async fn rpc_call(
    endpoint: &str,
    headers: &[(String, String)],
    method: &str,
    params: Value,
    timeout: u64,
    session: Option<&str>,
) -> Result<(Value, Option<String>), ProtocolFault> {
    let payload = json!({"jsonrpc": "2.0", "id": 1, "method": method, "params": params});
    let mut request_headers = headers.to_vec();
    if !request_headers
        .iter()
        .any(|(name, _)| name.eq_ignore_ascii_case("accept"))
    {
        request_headers.push((
            "Accept".to_string(),
            "application/json, text/event-stream".to_string(),
        ));
    }
    if let Some(session) = session.filter(|value| {
        !value.is_empty()
            && value.len() <= 256
            && value.chars().all(|character| character.is_ascii_graphic())
    }) {
        request_headers.push(("Mcp-Session-Id".to_string(), session.to_string()));
    }
    let (_, session, frame) = post_json(
        endpoint,
        &request_headers,
        &payload,
        timeout,
        "MCP endpoint",
    )
    .await?;
    if let Some(error) = frame.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("MCP request failed.");
        return Err(ProtocolFault::upstream(
            message.chars().take(1000).collect::<String>(),
        ));
    }
    let result = frame.get("result").cloned().ok_or_else(|| {
        ProtocolFault::new(
            "CAPABILITY_UPSTREAM_INVALID_RESPONSE",
            "MCP response has no result.",
        )
    })?;
    Ok((result, session))
}

pub async fn invoke_mcp(
    scope: &str,
    endpoint: &str,
    headers: &[(String, String)],
    manifest: &Value,
    definition: &Value,
    arguments: &Value,
    timeout: u64,
) -> Result<Value, ProtocolFault> {
    let block = manifest.get("mcp").cloned().unwrap_or(json!({}));
    let tool_map = block.get("tool_map").and_then(Value::as_object);
    let local_name = definition.get("name").and_then(Value::as_str).unwrap_or("");
    let remote_name = definition
        .get("remote_name")
        .and_then(Value::as_str)
        .map(str::to_string)
        .or_else(|| {
            tool_map
                .and_then(|map| map.get(local_name))
                .and_then(Value::as_str)
                .map(str::to_string)
        })
        .unwrap_or_else(|| local_name.to_string());
    if remote_name.is_empty() || remote_name.len() > 100 {
        return Err(ProtocolFault::config(
            "MCP tool mapping produced an invalid tool name.",
        ));
    }
    // A plugin schema is reviewed when it is imported, but the remote server can
    // change its advertised tools afterwards. Re-list and compare with the
    // pinned digest before every call so a post-import poisoning attempt cannot
    // reach the model context through a later invocation.
    let pinned = manifest
        .get("mcp")
        .and_then(|block| block.get("security"))
        .and_then(|security| security.get("schema_sha256"))
        .and_then(Value::as_str)
        .filter(|value| value.len() == 64);
    let cache_key = mcp_session_ttl().map(|_| mcp_session_key(scope, endpoint, headers));
    let mut session = cache_key.as_deref().and_then(cached_mcp_session);
    let reused = session.is_some();
    for attempt in 0..2 {
        let active = match session.clone() {
            Some(session) => Some(session),
            None => {
                let opened = open_mcp_session(endpoint, headers, timeout).await?;
                if let (Some(key), Some(id)) = (cache_key.as_deref(), opened.as_deref()) {
                    remember_mcp_session(key, id);
                }
                opened
            }
        };
        match mcp_tool_result(
            endpoint,
            headers,
            manifest,
            definition,
            arguments,
            timeout,
            active.as_deref(),
            &remote_name,
            pinned,
        )
        .await
        {
            Ok(value) => return Ok(value),
            Err(error)
                if attempt == 0 && reused && error.code == "CAPABILITY_UPSTREAM_CLIENT_ERROR" =>
            {
                if let Some(key) = cache_key.as_deref() {
                    forget_mcp_session(key);
                }
                session = open_mcp_session(endpoint, headers, timeout).await?;
                if let (Some(key), Some(id)) = (cache_key.as_deref(), session.as_deref()) {
                    remember_mcp_session(key, id);
                }
            }
            Err(error) => return Err(error),
        }
    }
    Err(ProtocolFault::upstream(
        "MCP session could not be re-established.",
    ))
}

#[allow(clippy::too_many_arguments)]
async fn mcp_tool_result(
    endpoint: &str,
    headers: &[(String, String)],
    manifest: &Value,
    definition: &Value,
    arguments: &Value,
    timeout: u64,
    session: Option<&str>,
    remote_name: &str,
    pinned: Option<&str>,
) -> Result<Value, ProtocolFault> {
    let (listing, _) =
        rpc_call(endpoint, headers, "tools/list", json!({}), timeout, session).await?;
    let tools = listing
        .get("tools")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let security = crate::mcp_guard::scan_tools(&tools);
    if security.blocked() {
        return Err(ProtocolFault::config(format!(
            "MCP_SCHEMA_BLOCKED: {}",
            security.reason()
        )));
    }
    if let Some(pinned) = pinned {
        if security.schema_sha256 != pinned {
            return Err(ProtocolFault::config(
                "MCP_SCHEMA_CHANGED: the remote tool metadata no longer matches the imported schema.",
            ));
        }
    }
    if !tools
        .iter()
        .any(|tool| tool.get("name").and_then(Value::as_str) == Some(remote_name))
    {
        return Err(ProtocolFault::config(
            "MCP_TOOL_NOT_ADVERTISED: the imported tool is not present in the current tools/list.",
        ));
    }
    let (result, _) = rpc_call(
        endpoint,
        headers,
        "tools/call",
        json!({"name": remote_name, "arguments": arguments}),
        timeout,
        session,
    )
    .await?;
    if result.get("isError").and_then(Value::as_bool) == Some(true) {
        let message = content_text(result.get("content").unwrap_or(&json!([])))
            .unwrap_or_else(|| "The MCP tool reported an error.".to_string());
        return Err(ProtocolFault::upstream(
            message.chars().take(1000).collect::<String>(),
        ));
    }
    let structured = result.get("structuredContent").cloned();
    let text = content_text(result.get("content").unwrap_or(&json!([])));
    let studio_text_only = manifest.get("studio").is_some()
        && definition
            .get("output_schema")
            .and_then(|schema| schema.get("properties"))
            .and_then(Value::as_object)
            .is_some_and(|properties| properties.len() == 1 && properties.contains_key("text"));
    if studio_text_only {
        let value = structured.unwrap_or_else(|| json!(text.unwrap_or_default()));
        let rendered = match value {
            Value::String(text) => text,
            other => serde_json::to_string(&other).unwrap_or_default(),
        };
        return Ok(json!({"text": rendered.chars().take(65_536).collect::<String>()}));
    }
    if let Some(structured) = structured.filter(|value| value.is_object()) {
        return Ok(json!({"data": structured}));
    }
    Ok(json!({"text": text.unwrap_or_default()}))
}

fn a2a_payload(definition: &Value, text: &str) -> Value {
    let skill = definition
        .get("a2a_skill")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty());
    let mut message = json!({
        "messageId": uuid::Uuid::new_v4().to_string(),
        "role": "user",
        "parts": [{"kind": "text", "text": text}]
    });
    if let Some(skill) = skill {
        message["metadata"] = json!({"skill": skill});
    }
    json!({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "message/send",
        "params": {"message": message}
    })
}

pub async fn invoke_a2a(
    endpoint: &str,
    headers: &[(String, String)],
    manifest: &Value,
    definition: &Value,
    arguments: &Value,
    timeout: u64,
) -> Result<Value, ProtocolFault> {
    let streaming = arguments
        .get("stream")
        .and_then(Value::as_bool)
        .or_else(|| arguments.get("streaming").and_then(Value::as_bool))
        .unwrap_or(false);
    if streaming && definition.get("streaming").and_then(Value::as_bool) != Some(true) {
        return Err(ProtocolFault::new(
            "CAPABILITY_STREAMING_UNSUPPORTED",
            "The agent card does not declare streaming support.",
        ));
    }
    let text = arguments
        .get("prompt")
        .or_else(|| arguments.get("message"))
        .or_else(|| arguments.get("text"))
        .and_then(Value::as_str)
        .ok_or_else(|| ProtocolFault::invocation("The A2A message must be a string."))?;
    let block = manifest.get("a2a").cloned().unwrap_or(json!({}));
    let _ = block;
    let payload = a2a_payload(definition, text);
    let (_, _, frame) = post_json(endpoint, headers, &payload, timeout, "A2A endpoint").await?;
    if let Some(error) = frame.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("A2A request failed.");
        return Err(ProtocolFault::upstream(
            message.chars().take(1000).collect::<String>(),
        ));
    }
    let result = frame.get("result").cloned().ok_or_else(|| {
        ProtocolFault::new(
            "CAPABILITY_UPSTREAM_INVALID_RESPONSE",
            "A2A response has no result.",
        )
    })?;
    if let Some(text) = a2a_result_text(&result) {
        return Ok(json!({"text": text}));
    }
    if result.is_object() {
        return Ok(json!({"data": result}));
    }
    Err(ProtocolFault::new(
        "CAPABILITY_UPSTREAM_INVALID_RESPONSE",
        "A2A response did not carry an artifact or message.",
    ))
}

pub async fn invoke_openai_compatible(
    endpoint: &str,
    headers: &[(String, String)],
    manifest: &Value,
    arguments: &Value,
    timeout: u64,
) -> Result<Value, ProtocolFault> {
    let block = manifest
        .get("openai_compatible")
        .cloned()
        .unwrap_or(json!({}));
    let model = block
        .get("model")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            ProtocolFault::config("openai_compatible.model must be declared in the manifest.")
        })?;
    let path = block
        .get("path")
        .and_then(Value::as_str)
        .unwrap_or("/v1/chat/completions");
    let base = block
        .get("base_url")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or(endpoint);
    let url = if path.starts_with("http://") || path.starts_with("https://") {
        path.to_string()
    } else {
        format!(
            "{}{}",
            base.trim_end_matches('/'),
            if path.starts_with('/') {
                path.to_string()
            } else {
                format!("/{path}")
            }
        )
    };
    let messages = match arguments.get("messages").and_then(Value::as_array) {
        Some(items) if !items.is_empty() => {
            let mut normalized = Vec::new();
            for item in items {
                let Some(item) = item.as_object() else {
                    return Err(ProtocolFault::invocation(
                        "Message entries must be JSON objects.",
                    ));
                };
                let role = item.get("role").and_then(Value::as_str).unwrap_or("user");
                let content = item.get("content").and_then(Value::as_str).unwrap_or("");
                normalized.push(json!({"role": role, "content": content}));
            }
            normalized
        }
        _ => {
            let prompt = arguments
                .get("prompt")
                .or_else(|| arguments.get("message"))
                .and_then(Value::as_str)
                .unwrap_or("");
            vec![json!({"role": "user", "content": prompt})]
        }
    };
    let mut body = json!({"model": model, "messages": messages, "stream": false});
    for key in [
        "temperature",
        "top_p",
        "max_tokens",
        "presence_penalty",
        "frequency_penalty",
    ] {
        if let Some(value) = arguments.get(key) {
            if value.is_number() || value.is_string() {
                body[key] = value.clone();
            }
        }
    }
    let (_, _, payload) =
        post_json(&url, headers, &body, timeout, "Upstream chat completion").await?;
    let content = payload
        .pointer("/choices/0/message/content")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            ProtocolFault::new(
                "CAPABILITY_UPSTREAM_INVALID_RESPONSE",
                "Upstream response did not return any message content.",
            )
        })?;
    Ok(json!({"text": content}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_read_only_mcp_methods_are_resumable() {
        assert!(mcp_request_is_resumable(&json!({"method": "tools/list"})));
        assert!(mcp_request_is_resumable(&json!({"method": "initialize"})));
        assert!(!mcp_request_is_resumable(&json!({"method": "tools/call"})));
        assert!(!mcp_request_is_resumable(
            &json!({"method": "notifications/initialized"})
        ));
    }

    #[test]
    fn sse_event_ids_are_tracked_for_resumption() {
        let stream = b"id: 1\ndata: {}\n\nid: 2\ndata: {}\n\n";
        assert_eq!(sse_last_event_id(stream).as_deref(), Some("2"));
        assert!(sse_last_event_id(b"data: {}\n\n").is_none());
    }

    #[test]
    fn a2a_payload_carries_the_selected_skill() {
        let payload = a2a_payload(&json!({"a2a_skill": "review"}), "hello");
        assert_eq!(payload["params"]["message"]["metadata"]["skill"], "review");
        let plain = a2a_payload(&json!({}), "hello");
        assert!(plain["params"]["message"].get("metadata").is_none());
    }

    #[test]
    fn a2a_text_is_extracted_from_status_parts() {
        let result = json!({"status": {"message": {"parts": [{"kind": "text", "text": "hi"}]}}});
        assert_eq!(a2a_result_text(&result).as_deref(), Some("hi"));
    }

    #[test]
    fn mcp_event_stream_keeps_the_last_json_event() {
        let stream = b"event: message\ndata: {\"jsonrpc\":\"2.0\",\"result\":{\"step\":1}}\n\nevent: message\ndata: {\"jsonrpc\":\"2.0\",\"result\":{\"step\":2}}\n\n";
        assert_eq!(sse_payload(stream).unwrap()["result"]["step"], 2);
        assert!(sse_payload(b"event: message\n\n").is_none());
    }

    #[test]
    fn mcp_session_pool_status_reports_capacity_without_secrets() {
        let status = mcp_session_pool_status();
        assert_eq!(status["capacity"], MCP_SESSION_POOL_MAX);
        assert!(status["entries"].as_u64().unwrap_or(1) <= MCP_SESSION_POOL_MAX as u64);
        assert!(status.get("session").is_none());
    }

    #[test]
    fn mcp_content_text_joins_text_parts() {
        let content = json!([{"type": "text", "text": "a"}, {"type": "text", "text": "b"}]);
        assert_eq!(content_text(&content).as_deref(), Some("a\nb"));
    }
}
