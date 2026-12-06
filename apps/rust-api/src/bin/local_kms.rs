use std::net::SocketAddr;

use ai_agent_stack_api::local_kms::{router, KmsState};
use tokio::net::TcpListener;

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    let listen = std::env::var("KMS_LISTEN").unwrap_or_else(|_| "0.0.0.0:8100".into());
    let kek = std::env::var("KMS_KEK_FILE")?;
    let token = std::env::var("KMS_TOKEN_FILE")?;
    let data = std::env::var("KMS_DATA_DIR").unwrap_or_else(|_| "/var/lib/ai-agent-kms".into());
    let state = KmsState::load(&kek, &token, &data)?;
    let address: SocketAddr = listen.parse()?;
    let listener = TcpListener::bind(address).await?;
    tracing::info!(%address, "local KMS listening");
    axum::serve(listener, router(state)).await?;
    Ok(())
}
