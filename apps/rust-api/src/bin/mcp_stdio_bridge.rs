//! Stdio bridge for the platform MCP server.
//!
//! Usage:
//!   MCP_ENDPOINT=https://host/api/v1/tenants/T/projects/P/mcp/ \
//!   MCP_AUTH_HEADER='Cookie: session=...' mcp_stdio_bridge
//!
//! The process speaks newline-delimited JSON-RPC on stdin/stdout and forwards
//! every frame to the authenticated HTTP endpoint. It holds no database or
//! filesystem authority of its own.

use std::time::Duration;

use ai_agent_stack_api::mcp_stdio;
use serde_json::Value;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let endpoint = std::env::var("MCP_ENDPOINT")
        .map_err(|_| "MCP_ENDPOINT must name the project MCP endpoint")?;
    let auth = std::env::var("MCP_AUTH_HEADER").ok();
    let timeout = std::env::var("MCP_TIMEOUT_SECONDS")
        .ok()
        .and_then(|value| value.parse::<u64>().ok())
        .unwrap_or(30);
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(timeout))
        .redirect(reqwest::redirect::Policy::none())
        .build()?;
    let stdin = tokio::io::stdin();
    let stdout = tokio::io::stdout();
    mcp_stdio::serve_stream(stdin, stdout, |request: Value| {
        let client = client.clone();
        let endpoint = endpoint.clone();
        let auth = auth.clone();
        async move {
            let mut builder = client.post(&endpoint).json(&request);
            if let Some(header) = auth.as_deref() {
                let (name, value) = header
                    .split_once(':')
                    .ok_or_else(|| "MCP_AUTH_HEADER must be 'Name: value'".to_string())?;
                builder = builder.header(name.trim(), value.trim());
            }
            let response = builder.send().await.map_err(|cause| cause.to_string())?;
            if !response.status().is_success() {
                return Err(format!(
                    "MCP endpoint returned HTTP {}",
                    response.status().as_u16()
                ));
            }
            response
                .json::<Value>()
                .await
                .map_err(|cause| cause.to_string())
        }
    })
    .await?;
    Ok(())
}
