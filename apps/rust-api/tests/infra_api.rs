use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::identity::session_token_hash;
use ai_agent_stack_api::proxy::{router, AppState};
use axum::body::Body;
use axum::http::{Request, StatusCode};
use base64::Engine;
use serde_json::{json, Value};
use tower::ServiceExt;

async fn state() -> AppState {
    let path = std::env::temp_dir().join(format!("rust-infra-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    for statement in [

        "CREATE TABLE platform_users (id INTEGER PRIMARY KEY, username VARCHAR(150) NOT NULL UNIQUE, email VARCHAR(254) NOT NULL DEFAULT '', is_staff INTEGER NOT NULL DEFAULT 0, is_active INTEGER NOT NULL DEFAULT 1)",

        "CREATE TABLE platform_credentials (user_id INTEGER NOT NULL, credential_type VARCHAR(32) NOT NULL, credential_hash TEXT NOT NULL, PRIMARY KEY (user_id, credential_type))",

        "CREATE TABLE rust_sessions (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, expires_at DATETIME NOT NULL, created_at DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE platform_session_activity (token_hash CHAR(64) PRIMARY KEY, user_id INTEGER NOT NULL, created_at DATETIME NOT NULL, last_activity DATETIME NOT NULL, revoked_at DATETIME)",
        "CREATE TABLE core_tenantmembership (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_project (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL)",
        "CREATE TABLE core_projectmembership (id TEXT PRIMARY KEY, project_id TEXT NOT NULL, user_id INTEGER NOT NULL, role VARCHAR(16) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_infrastructurenetworkprofile (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, project_id TEXT NOT NULL, profile TEXT NOT NULL, updated_by_id INTEGER, created_at DATETIME NOT NULL, updated_at DATETIME NOT NULL)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO platform_users (id, username, email, is_staff, is_active) VALUES (1, 'alice', 'alice@example.com', 0, 1)").execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_tenantmembership (id, tenant_id, user_id, role, created_at) VALUES ('m1', 'tenant', 1, 'owner', datetime('now'))").execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO core_project (id, tenant_id) VALUES ('project', 'tenant')")
        .execute(&pool)
        .await
        .unwrap();
    let session = session_token_hash("session-1");
    sqlx::query("INSERT INTO rust_sessions (token_hash, user_id, expires_at, created_at) VALUES (?, 1, datetime('now', '+1 day'), CURRENT_TIMESTAMP)").bind(session).execute(&pool).await.unwrap();
    pool.close().await;
    let config = Config::for_test("127.0.0.1:0".into(), url, Some("secret".to_string()));
    AppState::new(config).unwrap()
}

fn profile_body() -> Value {
    json!({"profile": {"dns_servers": ["10.10.0.2"], "networks": [
        {"name": "control", "role": "control", "vlan": 70, "cidr": "10.10.0.0/24", "gateway_ipv4": "10.10.0.1", "ip_pools": [{"start": "10.10.0.10", "end": "10.10.0.20"}], "interface": "eno1", "host_roles": ["control_plane", "worker"], "default_route": true},
        {"name": "provisioning", "role": "provisioning", "vlan": 70, "cidr": "10.30.0.0/24", "ip_pools": [{"start": "10.30.0.10", "end": "10.30.0.30"}], "interface": "eno1", "host_roles": ["control_plane", "worker"]},
        {"name": "data", "role": "data", "vlan": 71, "cidr": "10.20.0.0/24", "gateway_ipv4": "10.20.0.1", "ip_pools": [{"start": "10.20.0.10", "end": "10.20.0.30"}], "bond": {"name": "bond-data", "interfaces": ["eno2", "eno3"], "mode": "802.3ad"}, "host_roles": ["worker", "storage"]}
    ]}})
}

async fn call(state: &AppState, method: &str, body: Option<Value>) -> (StatusCode, Value) {
    let mut builder = Request::builder()
        .method(method)
        .uri("/api/v1/tenants/tenant/projects/project/infrastructure-networks/")
        .header(
            "cookie",
            "sessionid=session-1; csrftoken=0123456789abcdef0123456789abcdef",
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        );
    if body.is_some() {
        builder = builder.header("content-type", "application/json");
    }
    let response = router(state.clone())
        .oneshot(
            builder
                .body(
                    body.map(|value| Body::from(value.to_string()))
                        .unwrap_or_else(Body::empty),
                )
                .unwrap(),
        )
        .await
        .unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    (
        status,
        serde_json::from_slice(&bytes).unwrap_or(Value::Null),
    )
}

#[tokio::test]
async fn stores_valid_profile_and_renders_network_data() {
    let state = state().await;
    let (status, body) = call(&state, "GET", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["generated"], Value::Null);
    let (status, body) = call(&state, "PUT", Some(profile_body())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(body["profile"]["networks"].as_array().unwrap().len(), 3);
    assert_eq!(
        body["generated"]["role_network_data"]["worker"]["links"]["vlans"][0]["vlanId"],
        70
    );
    assert_eq!(body["generated"]["ip_pools"].as_array().unwrap().len(), 3);
    let (status, body) = call(&state, "GET", None).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert!(body["generated"].is_object());
}

#[tokio::test]
async fn rejects_overlapping_control_and_data_cidrs() {
    let state = state().await;
    let mut payload = profile_body();
    payload["profile"]["networks"][2]["cidr"] = json!("10.10.0.128/25");
    payload["profile"]["networks"][2]["gateway_ipv4"] = json!("10.10.0.129");
    payload["profile"]["networks"][2]["ip_pools"] =
        json!([{"start": "10.10.0.130", "end": "10.10.0.140"}]);
    let (status, body) = call(&state, "PUT", Some(payload)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
    assert_eq!(body["detail"], "INFRA_NETWORK_CIDR_OVERLAP");
}

#[tokio::test]
async fn imports_xlsx_lld_through_the_http_contract() {
    let state = state().await;
    let encoded = base64::engine::general_purpose::STANDARD
        .encode(include_bytes!("fixtures/lld-networks.xlsx"));
    let payload = json!({
        "mode": "lld",
        "format": "xlsx",
        "content_base64": encoded,
    });
    let request = Request::builder()
        .method("POST")
        .uri("/api/v1/tenants/tenant/projects/project/infrastructure-networks/lld/")
        .header("content-type", "application/json")
        .header(
            "cookie",
            "sessionid=session-1; csrftoken=0123456789abcdef0123456789abcdef",
        )
        .header(
            "x-csrftoken",
            format!("{}{}", "a".repeat(32), "0123456789abcdef0123456789abcdef"),
        )
        .body(Body::from(payload.to_string()))
        .unwrap();
    let response = router(state).oneshot(request).await.unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    let bytes = axum::body::to_bytes(response.into_body(), 1024 * 1024)
        .await
        .unwrap();
    let body: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(body["profile"]["networks"].as_array().unwrap().len(), 3);
    assert_eq!(body["profile"]["networks"][0]["name"], "management");
    assert_eq!(body["source"], "lld");
}

#[tokio::test]
async fn accepts_user_named_secondary_segments_without_cidr_or_host_roles() {
    let state = state().await;
    let mut payload = profile_body();
    let secondary = json!({
        "name": "team-a-telemetry",
        "vlan": 4000,
        "interface": "bond-data",
        "ip_pools": [{"start": "10.40.7.10", "end": "10.40.7.42", "prefix": 24}],
        "allocations": {"node-1": "10.40.7.10"}
    });
    payload["profile"]["networks"]
        .as_array_mut()
        .unwrap()
        .push(secondary);
    let (status, body) = call(&state, "PUT", Some(payload)).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let network = &body["profile"]["networks"][3];
    assert_eq!(network["role"], "secondary");
    assert_eq!(network["cidr"], "10.40.7.0/24");
    assert_eq!(
        network["host_roles"],
        json!(["control_plane", "worker", "storage"])
    );
    assert_eq!(network["allocations"]["node-1"], "10.40.7.10");
}
