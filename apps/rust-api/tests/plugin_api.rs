use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use serde_json::{json, Value};
use tower::ServiceExt;

const SECRET: &str = "local-only-change-before-production";
const TENANT: &str = "11111111-1111-1111-1111-111111111111";
const PROJECT: &str = "22222222-2222-2222-2222-222222222222";
const PLUGIN: &str = "33333333-3333-3333-3333-333333333333";
const INSTALLATION: &str = "44444444-4444-4444-4444-444444444444";
const SESSION: &str = "owner-session";
const VIEWER_SESSION: &str = "viewer-session";

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-plugin-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE auth_user (id INTEGER PRIMARY KEY, username VARCHAR(150) NOT NULL, email VARCHAR(254) NOT NULL, is_staff INTEGER NOT NULL, is_active INTEGER NOT NULL)",

        "CREATE TABLE platform_users (id INTEGER PRIMARY KEY, username VARCHAR(150) NOT NULL UNIQUE, email VARCHAR(254) NOT NULL DEFAULT '', is_staff INTEGER NOT NULL DEFAULT 0, is_active INTEGER NOT NULL DEFAULT 1)",

        "CREATE TABLE platform_credentials (user_id INTEGER NOT NULL, credential_type VARCHAR(32) NOT NULL, credential_hash TEXT NOT NULL, PRIMARY KEY (user_id, credential_type))",

        "CREATE TABLE rust_sessions (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, expires_at DATETIME NOT NULL, created_at DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE platform_session_activity (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, created_at DATETIME NOT NULL, last_activity DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE core_tenant (id TEXT PRIMARY KEY, name VARCHAR(120) NOT NULL, slug VARCHAR(80) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_tenantmembership (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_project (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, name VARCHAR(120) NOT NULL, slug VARCHAR(80) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_projectmembership (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_auditevent (id TEXT PRIMARY KEY, tenant_id TEXT, project_id TEXT, actor_id INTEGER, event_type VARCHAR(120) NOT NULL, resource_type VARCHAR(80) NOT NULL, resource_id VARCHAR(64) NOT NULL, outcome VARCHAR(16) NOT NULL, request_id VARCHAR(64) NOT NULL, remote_addr TEXT, user_agent VARCHAR(256) NOT NULL, metadata TEXT NOT NULL, previous_hash VARCHAR(64) NOT NULL, event_hash VARCHAR(64) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_agentplugindefinition (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, created_by_id INTEGER NOT NULL, plugin_key VARCHAR(100) NOT NULL, name VARCHAR(120) NOT NULL, description TEXT NOT NULL, version VARCHAR(40) NOT NULL, protocol VARCHAR(32) NOT NULL, endpoint_url VARCHAR(500) NOT NULL, auth_required BOOLEAN NOT NULL, credential_ref VARCHAR(2048) NOT NULL, capabilities TEXT NOT NULL, manifest TEXT NOT NULL, input_schema TEXT NOT NULL, output_schema TEXT NOT NULL, timeout_seconds INTEGER NOT NULL, max_concurrency INTEGER NOT NULL, mcp_security TEXT NOT NULL DEFAULT '{}', enabled BOOLEAN NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_agentdefinition (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, created_by_id INTEGER NOT NULL, name VARCHAR(120) NOT NULL, slug VARCHAR(80) NOT NULL, description TEXT NOT NULL, draft_config TEXT NOT NULL, current_version INTEGER NOT NULL, is_archived BOOLEAN NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
        "CREATE TABLE core_agentversion (id TEXT PRIMARY KEY, agent_id TEXT NOT NULL, version INTEGER NOT NULL, config_snapshot TEXT NOT NULL, created_by_id INTEGER NOT NULL, published_at DATETIME NOT NULL)",
        "CREATE TABLE core_agentcapabilityinvocation (id TEXT PRIMARY KEY, installation_id TEXT NOT NULL, capability VARCHAR(100) NOT NULL, protocol VARCHAR(32) NOT NULL, status VARCHAR(16) NOT NULL, error_code VARCHAR(64) NOT NULL, latency_ms INTEGER NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_agentplugincredential (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, created_by_id INTEGER NOT NULL, name VARCHAR(120) NOT NULL, sealed_value TEXT NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_agentplugininstallation (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, plugin_id TEXT NOT NULL, plugin_version VARCHAR(40) NOT NULL, status VARCHAR(16) NOT NULL, granted_capabilities TEXT NOT NULL, credential_ref VARCHAR(200) NOT NULL, installed_by_id INTEGER NOT NULL, revision INTEGER NOT NULL, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (1, 'alice', 'alice@example.com', 0, 1)")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_tenant (id, name, slug, created_at) VALUES (?, 'Acme', 'acme', datetime('now'))")
        .bind(TENANT)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES (?, ?, 1, 'owner', datetime('now'))")
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(TENANT)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_project (id, tenant_id, name, slug, created_at) VALUES (?, ?, 'Console', 'console', datetime('now'))")
        .bind(PROJECT)
        .bind(TENANT)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) VALUES (?, ?, 1, 'editor', datetime('now'))")
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(PROJECT)
        .execute(&pool)
        .await
        .unwrap();
    let manifest = json!({"capabilities": [{"name": "weather.lookup", "risk_level": "low", "description": "Lookup weather"}]});
    sqlx::query("INSERT INTO core_agentplugindefinition (id, tenant_id, created_by_id, plugin_key, name, description, version, protocol, endpoint_url, auth_required, credential_ref, capabilities, manifest, input_schema, output_schema, timeout_seconds, max_concurrency, enabled, created_at, updated_at) VALUES (?, ?, 1, 'weather', 'Weather', '', '1.0.0', 'http_json', 'https://example.com', 0, '', '[]', ?, '{}', '{}', 60, 4, 1, datetime('now'), datetime('now'))")
        .bind(PLUGIN)
        .bind(TENANT)
        .bind(manifest.to_string())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_agentplugininstallation (id, tenant_id, project_id, plugin_id, plugin_version, status, granted_capabilities, credential_ref, installed_by_id, revision, created_at, updated_at) VALUES (?, ?, ?, ?, '1.0.0', 'installed', '[]', '', 1, 1, datetime('now'), datetime('now'))")
        .bind(INSTALLATION)
        .bind(TENANT)
        .bind(PROJECT)
        .bind(PLUGIN)
        .execute(&pool)
        .await
        .unwrap();
    let draft = json!({"kind": "marketplace_agent", "plugin_key": "weather", "plugin_version": "1.0.0", "installation_id": INSTALLATION, "capability": "weather.lookup", "protocol": "http_json", "risk_level": "low"});
    sqlx::query("INSERT INTO core_agentdefinition (id, tenant_id, project_id, created_by_id, name, slug, description, draft_config, current_version, is_archived, created_at, updated_at) VALUES ('agent-1', ?, ?, 1, 'Weather Agent', 'weather-agent', '', ?, 1, 0, datetime('now'), datetime('now'))")
        .bind(TENANT).bind(PROJECT).bind(draft.to_string()).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_agentversion (id, agent_id, version, config_snapshot, created_by_id, published_at) VALUES ('version-1', 'agent-1', 1, '{}', 1, datetime('now'))")
        .execute(&pool).await.unwrap();
    let data = session_token_hash(SESSION);
    sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, 1, datetime('now', '+1 day'), CURRENT_TIMESTAMP)").bind(&data).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (2, 'bob', 'bob@example.com', 0, 1)")
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES (?, ?, 2, 'viewer', datetime('now'))")
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(TENANT)
        .execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_projectmembership (id, project_id, user_id, role, created_at) VALUES (?, ?, 2, 'viewer', datetime('now'))")
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(PROJECT)
        .execute(&pool).await.unwrap();
    let viewer = session_token_hash(VIEWER_SESSION);
    sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, 2, datetime('now', '+1 day'), CURRENT_TIMESTAMP)").bind(&viewer).execute(&pool).await.unwrap();
    pool.close().await;
    let config = Config::for_test("127.0.0.1:0".into(), url, Some(SECRET.to_string()));
    AppState::new(config).unwrap()
}

async fn call(
    state: &AppState,
    method: &str,
    uri: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    call_as(state, method, uri, SESSION, body).await
}

async fn call_as(
    state: &AppState,
    method: &str,
    uri: &str,
    session: &str,
    body: Option<Value>,
) -> (StatusCode, Value) {
    let request = Request::builder()
        .method(method)
        .uri(uri)
        .header("x-session-token", session);
    let request = match body {
        Some(body) => request
            .header("content-type", "application/json")
            .body(Body::from(body.to_string()))
            .unwrap(),
        None => request.body(Body::empty()).unwrap(),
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
async fn lists_plugins_and_changes_installation_status() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "GET",
        &format!("/api/v1/tenants/{TENANT}/agent-plugins/"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["plugin_key"], "weather");
    assert_eq!(body[0]["capabilities"][0], "weather.lookup");
    assert_eq!(body[0]["capability_definitions"][0]["risk_level"], "low");
    assert_eq!(body[0]["credential_configured"], false);

    let installations =
        format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-plugin-installations/");
    let (status, body) = call(&state, "GET", &installations, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["plugin"]["name"], "Weather");
    assert_eq!(body[0]["status"], "installed");

    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-plugin-installations/{INSTALLATION}/status/"),
        Some(json!({"status": "disabled"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["status"], "disabled");

    let (status, _) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-plugin-installations/{INSTALLATION}/status/"),
        Some(json!({"status": "bogus"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
}

#[tokio::test]
async fn reads_the_marketplace_catalog() {
    let state = state().await;
    let base = format!("/api/v1/tenants/{TENANT}/marketplace/catalog/");
    let (status, body) = call(&state, "GET", &base, None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["count"], 1);
    assert_eq!(body["entries"][0]["plugin_key"], "weather");
    assert_eq!(body["entries"][0]["installation_status"], "not_installed");
    assert_eq!(
        body["entries"][0]["capabilities"][0]["name"],
        "weather.lookup"
    );

    let uri = format!("{base}?project_id={PROJECT}&installed=true");
    let (status, body) = call(&state, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(body["count"], 1);
    assert_eq!(body["entries"][0]["installed"], true);
    assert_eq!(body["entries"][0]["installation_id"], INSTALLATION);

    let uri = format!("{base}?installed=maybe");
    let (status, body) = call(&state, "GET", &uri, None).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["detail"], "installed filter must be true or false.");

    let detail = format!("{base}weather/?project_id={PROJECT}");
    let (status, body) = call(&state, "GET", &detail, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        body["manifest"]["capabilities"][0]["name"],
        "weather.lookup"
    );
    assert!(body["input_schema"].is_object());
}

#[tokio::test]
async fn plugin_detail_toggles_enabled() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "GET",
        &format!("/api/v1/agent-plugins/{PLUGIN}/"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugin_key"], "weather");
    assert_eq!(body["enabled"], true);

    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-plugins/{PLUGIN}/"),
        Some(json!({"enabled": false})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], false);
}

#[tokio::test]
async fn lists_project_agent_capabilities() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "GET",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-capabilities/"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let entries = body["capabilities"].as_array().unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0]["name"], "weather.lookup");
    assert_eq!(entries[0]["installation_id"], INSTALLATION);
}

#[tokio::test]
async fn lists_marketplace_agents_with_availability() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "GET",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/marketplace-agents/"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let agents = body["agents"].as_array().unwrap();
    assert_eq!(agents.len(), 1);
    assert_eq!(agents[0]["capability"], "weather.lookup");
    assert_eq!(agents[0]["available"], true);
}

#[tokio::test]
async fn lists_plugin_versions_for_key() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "GET",
        &format!("/api/v1/tenants/{TENANT}/agent-plugins/versions/?plugin_key=weather"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body.as_array().unwrap().len(), 1);
    assert_eq!(body[0]["version"], "1.0.0");
    assert_eq!(body[0]["is_active"], true);
}

#[tokio::test]
async fn activates_plugin_version_and_migrates_installations() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-plugins/{PLUGIN}/activate/"),
        None,
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["enabled"], true);
    assert_eq!(body["migration"]["installations"], 1);
}

#[tokio::test]
async fn rotates_installation_credential() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    sqlx::query("UPDATE core_agentplugindefinition SET auth_required = 1")
        .execute(pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO core_agentplugincredential (id, tenant_id, created_by_id, name, sealed_value, created_at) VALUES ('cred-1', ?, 1, 'Weather', 'sealed', datetime('now'))")
        .bind(TENANT)
        .execute(pool)
        .await
        .unwrap();
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-plugin-installations/{INSTALLATION}/credential/"),
        Some(json!({"credential_ref": "plugin://cred-1"})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["credential_configured"], true);
    assert_eq!(body["plugin"]["auth_required"], true);
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-plugin-installations/{INSTALLATION}/credential/"),
        Some(json!({"credential_ref": "plugin://missing"})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["error"]["code"], "CREDENTIAL_ACCESS_DENIED");
}

#[tokio::test]
async fn binds_plugin_capabilities_to_marketplace_agents() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-plugin-installations/{INSTALLATION}/bind-agent/"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let bound = body["bound"].as_array().unwrap();
    assert_eq!(bound.len(), 1);
    assert_eq!(bound[0]["capability"], "weather.lookup");
    assert_eq!(bound[0]["agent_version"], 2);
    assert_eq!(bound[0]["definition_created"], false);
    assert_eq!(bound[0]["version_created"], true);

    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-plugin-installations/{INSTALLATION}/bind-agent/"),
        Some(json!({})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["bound"][0]["agent_version"], 2);
    assert_eq!(body["bound"][0]["version_created"], false);
}

#[tokio::test]
async fn rejects_unknown_capability_when_binding_agents() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/agent-plugin-installations/{INSTALLATION}/bind-agent/"),
        Some(json!({"capabilities": ["weather.nope"]})),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["code"], "BINDING_CAPABILITY_NOT_DECLARED");
}

fn openapi_document() -> Value {
    json!({
        "openapi": "3.0.0",
        "paths": {
            "/weather": {
                "get": {
                    "operationId": "weather_lookup",
                    "summary": "Lookup weather",
                    "parameters": [
                        {"name": "city", "in": "query", "required": true, "schema": {"type": "string"}}
                    ],
                    "responses": {"200": {"content": {"application/json": {"schema": {"type": "object"}}}}}
                }
            },
            "/echo": {
                "post": {
                    "operationId": "echo",
                    "requestBody": {"required": true, "content": {"application/json": {"schema": {"type": "object", "properties": {"text": {"type": "string"}}}}}},
                    "responses": {"200": {"content": {"application/json": {"schema": {"type": "object"}}}}}
                }
            }
        }
    })
}

#[tokio::test]
async fn studio_discovers_an_inline_openapi_document() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/agent-plugins/studio/discover/"),
        Some(json!({
            "plugin_type": "openapi",
            "base_url": "https://example.com",
            "document": openapi_document(),
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["protocol"], "http_json");
    assert_eq!(body["capabilities"].as_array().unwrap().len(), 2);
    assert_eq!(body["auth_mode"], "none");
}

#[tokio::test]
async fn studio_publishes_a_definition_and_installation() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/agent-plugins/studio/publish/"),
        Some(json!({
            "plugin_type": "openapi",
            "base_url": "https://example.com",
            "document": openapi_document(),
            "plugin_key": "openapi-demo",
            "name": "OpenAPI Demo",
            "project_id": PROJECT,
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["changed"], true);
    assert_eq!(body["definition"]["plugin_key"], "openapi-demo");
    assert_eq!(body["installation"]["status"], "installed");
}

#[tokio::test]
async fn studio_builds_an_oauth_authorize_url() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/agent-plugins/studio/oauth/authorize/"),
        Some(json!({
            "authorization_url": "https://example.com/authorize",
            "token_url": "https://example.com/token",
            "redirect_uri": "https://example.com/callback",
            "client_id": "client-1",
            "client_secret": "secret-1",
            "scope": "read",
        })),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let url = body["authorize_url"].as_str().unwrap();
    assert!(url.contains("code_challenge_method=S256"));
    assert!(url.contains("response_type=code"));
    assert!(!body["state"].as_str().unwrap().is_empty());
}

#[tokio::test]
async fn registers_plugin_definitions_and_installations() {
    let state = state().await;
    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/agent-plugins/"),
        Some(json!({
            "plugin_key": "calendar",
            "name": "Calendar",
            "version": "1.0.0",
            "protocol": "http_json",
            "endpoint_url": "https://calendar.example.com",
            "capabilities": ["calendar.read"],
            "auth_required": false
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");
    assert_eq!(body["plugin_key"], "calendar");
    assert_eq!(body["version"], "1.0.0");

    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/agent-plugins/"),
        Some(json!({
            "plugin_key": "Bad Key",
            "name": "Bad",
            "version": "1.0.0",
            "protocol": "http_json",
            "endpoint_url": "http://insecure.example.com"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");

    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-plugin-installations/"),
        Some(json!({"plugin_key": "weather", "granted_capabilities": []})),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["plugin"]["plugin_key"], "weather");
    assert_eq!(body["status"], "installed");

    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/agent-plugins/"),
        Some(json!({
            "plugin_key": "secure",
            "name": "Secure",
            "version": "1.0.0",
            "protocol": "http_json",
            "endpoint_url": "https://secure.example.com",
            "auth_required": true
        })),
    )
    .await;
    assert_eq!(status, StatusCode::CREATED, "{body}");

    let (status, body) = call(
        &state,
        "POST",
        &format!("/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-plugin-installations/"),
        Some(json!({
            "plugin_key": "secure",
            "credential_ref": "plugin://missing-credential"
        })),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
}

#[tokio::test]
async fn read_only_project_viewers_cannot_invoke_plugin_capabilities() {
    let state = state().await;
    let uri = format!(
        "/api/v1/tenants/{TENANT}/projects/{PROJECT}/agent-plugins/{PLUGIN}/capabilities/weather.lookup/invoke/"
    );
    let (status, body) = call_as(
        &state,
        "POST",
        &uri,
        VIEWER_SESSION,
        Some(json!({"arguments": {"city": "Xi'an"}})),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN, "{body}");
}
