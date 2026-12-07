use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const SECRET: &str = "local-only-change-before-production";
const SESSION: &str = "external-ai-session";
const TENANT: &str = "tenant-ext";
const PROJECT: &str = "project-ext";
const BASE: &str = "/api/v1/tenants/tenant-ext/projects/project-ext/external-agents/";

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-extai-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    let config = Config::for_test("127.0.0.1:0".into(), url, Some(SECRET.to_string()));
    let state = AppState::new(config).unwrap();
    state.migrate_identity().await.unwrap();
    let pool = state.identity_pool.clone().expect("pool");
    sqlx::query(
        "INSERT INTO platform_users (id, username, email, is_staff, is_active) \
         VALUES (1, 'extai', 'extai@example.com', 0, 1)",
    )
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenant (id, name, slug, created_at) \
         VALUES (?, 'Ext', 'ext', CURRENT_TIMESTAMP)",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_project (id, name, slug, created_at, tenant_id) \
         VALUES (?, 'Ext project', 'ext-project', CURRENT_TIMESTAMP, ?)",
    )
    .bind(PROJECT)
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) \
         VALUES ('membership-ext', ?, 1, 'owner', CURRENT_TIMESTAMP)",
    )
    .bind(TENANT)
    .execute(&pool)
    .await
    .unwrap();
    let hash = session_token_hash(SESSION);
    sqlx::query(
        "INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) \
         VALUES (?, 1, datetime('now', '+1 day'), CURRENT_TIMESTAMP)",
    )
    .bind(&hash)
    .execute(&pool)
    .await
    .unwrap();
    state
}

async fn call(
    state: &AppState,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let builder = Request::builder()
        .method(method)
        .uri(uri)
        .header(
            "cookie",
            format!(
                "sessionid={SESSION}; csrftoken={}",
                "0123456789abcdef0123456789abcdef"
            ),
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        )
        .header("content-type", "application/json");
    let request = match body {
        Some(body) => builder.body(Body::from(body.to_string())).unwrap(),
        None => builder.body(Body::empty()).unwrap(),
    };
    let response = router(state.clone()).oneshot(request).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 4 * 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn rejects_loopback_and_metadata_targets() {
    let state = state().await;
    for url in [
        "http://93.184.216.34/",
        "https://127.0.0.1/",
        "https://169.254.169.254/latest/meta-data/",
        "https://10.0.0.7/",
    ] {
        let (status, body) = call(
            &state,
            "POST",
            BASE,
            Some(json!({"name": "probe", "base_url": url, "protocol": "rest"})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{url}: {body}");
        assert_eq!(body["error"]["code"], "INVALID_URL");
    }
}

#[tokio::test]
async fn registers_lists_and_deletes_an_agent() {
    let state = state().await;
    let (status, _) = call(
        &state,
        "POST",
        BASE,
        Some(json!({
            "name": "Remote fleet",
            "base_url": "https://93.184.216.34/",
            "protocol": "rest",
            "auth_type": "none",
            "priority": 7
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, body) = call(&state, "GET", BASE, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["results"][0]["name"], "Remote fleet");
    assert_eq!(body["results"][0]["priority"], 7);
    assert!(body["results"][0].get("sealed_secret").is_none());

    let (status, _) = call(
        &state,
        "POST",
        BASE,
        Some(json!({"name": "Remote fleet", "base_url": "https://93.184.216.34/"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);

    let (status, invalid) = call(
        &state,
        "POST",
        BASE,
        Some(json!({
            "name": "Bad priority",
            "base_url": "https://93.184.216.34/",
            "priority": 101
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{invalid}");

    let id = body["results"][0]["id"].as_str().unwrap().to_string();
    let (status, _) = call(&state, "DELETE", &format!("{BASE}{id}/"), None).await;
    assert_eq!(status, StatusCode::OK);
    let (_, body) = call(&state, "GET", BASE, None).await;
    assert_eq!(body["results"].as_array().unwrap().len(), 0);
}

#[tokio::test]
async fn registers_mcp_with_a_pinned_tool_and_exposes_it() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        BASE,
        Some(json!({
            "name": "mcp-agent",
            "base_url": "https://93.184.216.34/mcp",
            "protocol": "mcp",
            "tool_name": "ask_agent",
            "source_url": "https://github.com/example/mcp-agent",
            "source_commit": "0123456789abcdef0123456789abcdef01234567",
            "host_confirmed": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let (status, body) = call(&state, "GET", BASE, None).await;
    assert_eq!(status, StatusCode::OK);
    assert!(body["protocols"]
        .as_array()
        .unwrap()
        .contains(&json!("mcp")));
    let agent = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["name"] == "mcp-agent")
        .unwrap();
    assert_eq!(agent["tool_name"], "ask_agent");
}

#[tokio::test]
async fn rejects_mcp_without_a_source_pin_or_host_confirmation() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        BASE,
        Some(json!({
            "name": "unpinned",
            "base_url": "https://93.184.216.34/mcp",
            "protocol": "mcp"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "MCP_SOURCE_PIN_REQUIRED");

    let (status, body) = call(
        &state,
        "POST",
        BASE,
        Some(json!({
            "name": "unconfirmed",
            "base_url": "https://93.184.216.34/mcp",
            "protocol": "mcp",
            "source_url": "https://github.com/example/mcp-agent",
            "source_commit": "0123456789abcdef0123456789abcdef01234567"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "MCP_HOST_UNCONFIRMED");

    let (status, body) = call(
        &state,
        "POST",
        BASE,
        Some(json!({
            "name": "short-pin",
            "base_url": "https://93.184.216.34/mcp",
            "protocol": "mcp",
            "source_url": "https://github.com/example/mcp-agent",
            "source_commit": "0123456",
            "host_confirmed": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "MCP_SOURCE_PIN_INVALID");
}

#[tokio::test]
async fn rejects_unknown_protocols() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        BASE,
        Some(json!({
            "name": "openapi-agent",
            "base_url": "https://93.184.216.34/",
            "protocol": "openapi"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "INVALID_PROTOCOL");
}

#[tokio::test]
async fn accepts_oauth_client_credentials_without_echoing_the_secret() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        BASE,
        Some(json!({
            "name": "oauth-agent",
            "base_url": "https://example.com",
            "protocol": "rest",
            "auth_type": "oauth_client_credentials",
            "oauth_token_url": "https://example.com/oauth/token",
            "oauth_client_id": "client-id",
            "oauth_client_secret": "client-secret",
            "oauth_scope": "external-agent.invoke",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");

    let (status, body) = call(&state, "GET", BASE, None).await;
    assert_eq!(status, StatusCode::OK);
    let agent = body["results"]
        .as_array()
        .unwrap()
        .iter()
        .find(|agent| agent["name"] == "oauth-agent")
        .unwrap();
    assert_eq!(agent["auth_type"], "oauth_client_credentials");
    assert!(agent.get("sealed_secret").is_none());
    assert!(agent.get("oauth_client_secret").is_none());
}

#[tokio::test]
async fn rejects_private_oauth_token_endpoints() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        BASE,
        Some(json!({
            "name": "oauth-private",
            "base_url": "https://example.com",
            "protocol": "rest",
            "auth_type": "oauth_client_credentials",
            "oauth_token_url": "https://127.0.0.1/oauth/token",
            "oauth_client_id": "client-id",
            "oauth_client_secret": "client-secret",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "INVALID_OAUTH_TOKEN_URL");
}

#[tokio::test]
async fn registry_delegation_requires_a_prompt_and_a_verified_agent() {
    let state = state().await;
    let (status, _) = call(
        &state,
        "POST",
        BASE,
        Some(json!({
            "name": "rest-agent",
            "base_url": "https://93.184.216.34/",
            "protocol": "rest"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, listed) = call(&state, "GET", BASE, None).await;
    let id = listed["results"][0]["id"].as_str().unwrap().to_string();
    let url = format!("{BASE}{id}/delegate/");
    let (status, body) = call(&state, "POST", &url, Some(json!({}))).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "PROMPT_REQUIRED");
    // The agent was never probed, so it is not in the delegation candidate set.
    let (status, body) = call(&state, "POST", &url, Some(json!({"prompt": "hello"}))).await;
    assert_eq!(status, StatusCode::CONFLICT, "{body}");
    assert_eq!(body["error"]["code"], "NO_EXTERNAL_AGENT");
}
