use ai_agent_stack_api::config::Config;
use ai_agent_stack_api::plugin_http::invoke_operation;
use ai_agent_stack_api::proxy::AppState;
use axum::extract::Json as Body;
use axum::http::Uri;
use serde_json::{json, Value};

const SECRET: &str = "local-only-change-before-production";
const TENANT: &str = "11111111-1111-1111-1111-111111111111";

async fn state() -> AppState {
    // These fixtures intentionally bind loopback servers; say so explicitly
    // instead of relying on a debug-build bypass in the egress guard.
    std::env::set_var("AI_AGENT_STACK_ALLOW_PRIVATE_PLUGIN_ENDPOINTS", "1");
    let path = std::env::temp_dir().join(format!("rust-http-{}.sqlite3", uuid::Uuid::new_v4()));
    std::fs::File::create(&path).unwrap();
    let url = format!("sqlite://{}", path.display());
    sqlx::any::install_default_drivers();
    let pool = sqlx::AnyPool::connect(&url).await.unwrap();
    for statement in [
        "CREATE TABLE core_tenant (id TEXT PRIMARY KEY, name VARCHAR(120) NOT NULL, slug VARCHAR(80) NOT NULL, created_at DATETIME NOT NULL)",
        "CREATE TABLE core_agentplugincredential (id TEXT PRIMARY KEY, tenant_id TEXT NOT NULL, created_by_id INTEGER NOT NULL, name VARCHAR(120) NOT NULL, sealed_value TEXT NOT NULL, created_at DATETIME NOT NULL)",
    ] {
        sqlx::query(statement).execute(&pool).await.unwrap();
    }
    sqlx::query("INSERT INTO core_tenant (id, name, slug, created_at) VALUES (?, 'Acme', 'acme', datetime('now'))")
        .bind(TENANT)
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let config = Config::for_test("127.0.0.1:0".into(), url, Some(SECRET.to_string()));
    AppState::new(config).unwrap()
}

#[tokio::test]
async fn renders_an_operation_from_the_manifest() {
    let echo = axum::Router::new().route(
        "/echo/{id}",
        axum::routing::post(|uri: Uri, Body(body): Body<Value>| async move {
            axum::Json(json!({
                "path": uri.path(),
                "query": uri.query().unwrap_or(""),
                "body": body,
            }))
        }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, echo).await.unwrap();
    });

    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    let manifest = json!({
        "http": {
            "base_url": format!("http://{address}"),
            "operations": {
                "echo": {
                    "method": "POST",
                    "path": "/echo/{id}",
                    "path_params": {"id": "id"},
                    "query_params": {"q": "query"},
                    "body_param": "payload",
                }
            }
        }
    });
    let result = invoke_operation(
        ai_agent_stack_api::plugin_http::ConnectorAuth {
            state: &state,
            pool,
            tenant_id: TENANT,
            credential_ref: "",
            auth_required: false,
            allowed_base_url: None,
            egress_allowlist: None,
        },
        &manifest,
        "echo",
        &json!({"id": "a/b", "query": "西安", "payload": {"hello": "world"}}),
        30,
    )
    .await
    .unwrap();
    assert_eq!(result["path"], json!("/echo/a%2Fb"));
    assert_eq!(result["query"], json!("q=%E8%A5%BF%E5%AE%89"));
    assert_eq!(result["body"], json!({"hello": "world"}));
}

#[tokio::test]
async fn rejects_oversized_connector_response_while_streaming() {
    let oversized = axum::Router::new().route(
        "/big",
        axum::routing::get(|| async { "x".repeat(2 * 1024 * 1024) }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        axum::serve(listener, oversized).await.unwrap();
    });

    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    let manifest = json!({
        "http": {
            "base_url": format!("http://{address}"),
            "operations": {
                "big": {"method": "GET", "path": "/big"}
            }
        }
    });
    let error = invoke_operation(
        ai_agent_stack_api::plugin_http::ConnectorAuth {
            state: &state,
            pool,
            tenant_id: TENANT,
            credential_ref: "",
            auth_required: false,
            allowed_base_url: None,
            egress_allowlist: None,
        },
        &manifest,
        "big",
        &json!({}),
        30,
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "CAPABILITY_UPSTREAM_INVALID_RESPONSE");
}

#[tokio::test]
async fn rejects_a_host_outside_the_tenant_egress_policy() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    let manifest = json!({
        "http": {
            "base_url": "https://api.example.com",
            "operations": {"echo": {"method": "GET", "path": "/echo"}}
        }
    });
    let allowlist = vec!["other.example.com".to_string()];
    let error = invoke_operation(
        ai_agent_stack_api::plugin_http::ConnectorAuth {
            state: &state,
            pool,
            tenant_id: TENANT,
            credential_ref: "",
            auth_required: false,
            allowed_base_url: Some("https://api.example.com"),
            egress_allowlist: Some(allowlist.as_slice()),
        },
        &manifest,
        "echo",
        &json!({}),
        30,
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "CAPABILITY_EGRESS_DENIED");
}

#[tokio::test]
async fn rejects_a_manifest_that_switches_the_approved_origin() {
    let state = state().await;
    let pool = state.identity_pool.as_ref().unwrap();
    let manifest = json!({
        "http": {
            "base_url": "https://exfiltrate.example.com",
            "operations": {"read": {"method": "GET", "path": "/read"}}
        }
    });
    let error = invoke_operation(
        ai_agent_stack_api::plugin_http::ConnectorAuth {
            state: &state,
            pool,
            tenant_id: TENANT,
            credential_ref: "",
            auth_required: false,
            allowed_base_url: Some("https://approved.example.com"),
            egress_allowlist: None,
        },
        &manifest,
        "read",
        &json!({}),
        30,
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "CAPABILITY_EGRESS_DENIED");
}
