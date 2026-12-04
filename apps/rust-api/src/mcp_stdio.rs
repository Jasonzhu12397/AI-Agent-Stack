//! Newline-delimited JSON-RPC transport for the platform MCP server.
//!
//! MCP clients launch a stdio server instead of posting HTTP. The bridge keeps
//! the same authorization, tenant and project checks by forwarding every frame
//! to the already authenticated HTTP endpoint; it never executes local tools.

use std::future::Future;

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

fn error_frame(id: Value, code: i64, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

/// Read frames until EOF and forward each request to `forward`.
///
/// Notifications produce no output frame, matching the Streamable HTTP
/// transport. A malformed frame is answered with the JSON-RPC parse error and
/// leaves the stream open so one bad line cannot end the session.
pub async fn serve_stream<R, W, F, Fut>(reader: R, mut writer: W, forward: F) -> std::io::Result<()>
where
    R: tokio::io::AsyncRead + Unpin,
    W: tokio::io::AsyncWrite + Unpin,
    F: Fn(Value) -> Fut,
    Fut: Future<Output = Result<Value, String>>,
{
    let mut reader = BufReader::new(reader);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).await? == 0 {
            return Ok(());
        }
        let frame = line.trim();
        if frame.is_empty() {
            continue;
        }
        let request: Value = match serde_json::from_str(frame) {
            Ok(value) => value,
            Err(_) => {
                let response = error_frame(Value::Null, -32700, "Parse error");
                writer
                    .write_all(format!("{}\n", response).as_bytes())
                    .await?;
                writer.flush().await?;
                continue;
            }
        };
        if !request.is_object()
            || request.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
            || request.get("method").and_then(Value::as_str).is_none()
        {
            let id = request.get("id").cloned().unwrap_or(Value::Null);
            let response = error_frame(id, -32600, "Invalid Request");
            writer
                .write_all(format!("{}\n", response).as_bytes())
                .await?;
            writer.flush().await?;
            continue;
        }
        let notification = request.get("id").is_none();
        let response = match forward(request).await {
            Ok(value) => value,
            Err(message) => {
                let id = Value::Null;
                error_frame(id, -32603, &message)
            }
        };
        if notification {
            continue;
        }
        writer
            .write_all(format!("{}\n", response).as_bytes())
            .await?;
        writer.flush().await?;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn forwards_requests_and_suppresses_notification_frames() {
        let (mut client, server) = tokio::io::duplex(4096);
        let (server_read, server_write) = tokio::io::split(server);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let task = serve_stream(server_read, server_write, |request| async move {
                if request["method"] == "notifications/initialized" {
                    return Ok(json!({}));
                }
                Ok(
                    json!({"jsonrpc": "2.0", "id": request["id"], "result": {"protocolVersion": "2025-06-18"}}),
                )
            });
            let _ = task.await;
            let _ = done_tx.send(());
        });
        client
            .write_all(b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"initialize\"}\n{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();
        client.flush().await.unwrap();
        let mut reader = BufReader::new(client);
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        assert!(line.contains("\"protocolVersion\":\"2025-06-18\""));
        assert_eq!(
            serde_json::from_str::<Value>(line.trim()).unwrap()["id"],
            json!(1)
        );
        drop(reader);
        let _ = done_rx.await;
    }

    #[tokio::test]
    async fn answers_malformed_and_invalid_frames_without_closing() {
        let (mut client, server) = tokio::io::duplex(4096);
        let (server_read, server_write) = tokio::io::split(server);
        let (done_tx, done_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let _ = serve_stream(server_read, server_write, |request| async move {
                Ok(json!({"jsonrpc": "2.0", "id": request["id"], "result": {}}))
            })
            .await;
            let _ = done_tx.send(());
        });
        client
            .write_all(b"not-json\n{\"jsonrpc\":\"1.0\",\"id\":2}\n")
            .await
            .unwrap();
        client.flush().await.unwrap();
        let mut reader = BufReader::new(client);
        for expected in ["-32700", "-32600"] {
            let mut line = String::new();
            reader.read_line(&mut line).await.unwrap();
            assert!(line.contains(expected), "{line}");
        }
        drop(reader);
        let _ = done_rx.await;
    }
}
