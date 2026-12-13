//! Streamable-HTTP MCP clients may receive an SSE response that ends before
//! the JSON-RPC result. Reconnecting with `Last-Event-ID` must resume the
//! stream instead of reporting an empty response. A stream without ids cannot
//! be resumed and must still fail closed.

use std::convert::Infallible;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;

use ai_agent_stack_api::plugin_protocols::invoke_mcp;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode};
use axum::response::sse::{Event, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use futures_util::stream;
use serde_json::{json, Value};

#[derive(Clone)]
struct AppState {
    resumable: bool,
    break_tool_call: bool,
    resumed: Arc<AtomicUsize>,
}

async fn rpc(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<Value>,
) -> Response {
    match body.get("method").and_then(Value::as_str).unwrap_or("") {
        "initialize" => (
            StatusCode::OK,
            [("mcp-session-id", "session-resume")],
            Json(json!({
                "jsonrpc": "2.0",
                "id": body.get("id").cloned().unwrap_or(Value::Null),
                "result": {"protocolVersion": "2025-03-26", "serverInfo": {"name": "fake"}, "capabilities": {}}
            })),
        )
            .into_response(),
        "notifications/initialized" => StatusCode::ACCEPTED.into_response(),
        "tools/list" => {
            if state.break_tool_call {
                return Json(json!({
                    "jsonrpc": "2.0",
                    "id": body.get("id").cloned().unwrap_or(Value::Null),
                    "result": {"tools": [{"name": "alpha", "description": "Reviewed tool.", "inputSchema": {"type": "object"}}]}
                }))
                .into_response();
            }
            let last_event_id = headers
                .get("last-event-id")
                .and_then(|value| value.to_str().ok());
            if last_event_id == Some("event-1") {
                state.resumed.fetch_add(1, Ordering::SeqCst);
                let payload = json!({
                    "jsonrpc": "2.0",
                    "id": body.get("id").cloned().unwrap_or(Value::Null),
                    "result": {"tools": [{"name": "alpha", "description": "Resumed tool.", "inputSchema": {"type": "object"}}]}
                });
                return Sse::new(stream::iter(vec![Ok::<_, Infallible>(
                    Event::default().id("event-2").data(payload.to_string()),
                )]))
                .into_response();
            }
            let mut event = Event::default().data("not-json");
            if state.resumable {
                event = event.id("event-1");
            }
            Sse::new(stream::iter(vec![Ok::<_, Infallible>(event)]))
                .into_response()
        }
        "tools/call" => {
            if state.break_tool_call {
                if headers.get("last-event-id").is_some() {
                    state.resumed.fetch_add(1, Ordering::SeqCst);
                    return Json(json!({
                        "jsonrpc": "2.0",
                        "id": body.get("id").cloned().unwrap_or(Value::Null),
                        "result": {"content": [{"type": "text", "text": "replayed"}]}
                    }))
                    .into_response();
                }
                return Sse::new(stream::iter(vec![Ok::<_, Infallible>(
                    Event::default().id("call-1").data("not-json"),
                )]))
                .into_response();
            }
            Json(json!({
                "jsonrpc": "2.0",
                "id": body.get("id").cloned().unwrap_or(Value::Null),
                "result": {"content": [{"type": "text", "text": "resumed ok"}]}
            }))
            .into_response()
        }
        other => panic!("unexpected method {other}"),
    }
}

async fn start(resumable: bool) -> (String, Arc<AtomicUsize>) {
    std::env::set_var("AI_AGENT_STACK_ALLOW_PRIVATE_PLUGIN_ENDPOINTS", "1");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let resumed = Arc::new(AtomicUsize::new(0));
    let router = Router::new().route("/", post(rpc)).with_state(AppState {
        resumable,
        break_tool_call: false,
        resumed: resumed.clone(),
    });
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (format!("http://{address}/"), resumed)
}

async fn start_breaking_tool_call() -> (String, Arc<AtomicUsize>) {
    std::env::set_var("AI_AGENT_STACK_ALLOW_PRIVATE_PLUGIN_ENDPOINTS", "1");
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    let resumed = Arc::new(AtomicUsize::new(0));
    let router = Router::new().route("/", post(rpc)).with_state(AppState {
        resumable: false,
        break_tool_call: true,
        resumed: resumed.clone(),
    });
    tokio::spawn(async move {
        axum::serve(listener, router).await.unwrap();
    });
    (format!("http://{address}/"), resumed)
}

fn manifest() -> Value {
    json!({
        "mcp": {"tool_map": {"alpha": "alpha"}, "security": {}},
        "studio": {"source": "test"}
    })
}

#[tokio::test]
async fn resumes_an_event_stream_with_last_event_id() {
    let (endpoint, resumed) = start(true).await;
    let result = invoke_mcp(
        "",
        &endpoint,
        &[],
        &manifest(),
        &json!({"name": "alpha"}),
        &json!({}),
        10,
    )
    .await
    .unwrap();
    assert_eq!(result["text"], "resumed ok");
    assert_eq!(resumed.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn rejects_an_unresumable_stream_without_event_ids() {
    let (endpoint, resumed) = start(false).await;
    let error = invoke_mcp(
        "",
        &endpoint,
        &[],
        &manifest(),
        &json!({"name": "alpha"}),
        &json!({}),
        10,
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "CAPABILITY_UPSTREAM_INVALID_RESPONSE");
    assert_eq!(resumed.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn does_not_replay_a_mutating_tool_call_after_a_dropped_stream() {
    let (endpoint, resumed) = start_breaking_tool_call().await;
    let error = invoke_mcp(
        "",
        &endpoint,
        &[],
        &manifest(),
        &json!({"name": "alpha"}),
        &json!({}),
        10,
    )
    .await
    .unwrap_err();
    assert_eq!(error.code, "CAPABILITY_UPSTREAM_ERROR");
    assert_eq!(resumed.load(Ordering::SeqCst), 0);
}
