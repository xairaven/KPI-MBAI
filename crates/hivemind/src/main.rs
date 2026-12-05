//! HiveMind emulator.

mod config;

use tracing::info;
use tracing_subscriber::EnvFilter;

use crate::config::{Config, LinkConfig};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = Config::load()?;
    let transport = match &config.link {
        LinkConfig::Grpc { gateway } => format!("grpc via {}", gateway.url),
        LinkConfig::Http { cc } => format!("http to {}", cc.url),
    };
    info!(hive_id = %config.hive.id, %transport, api = %config.api.listen, "configuration loaded");

    Ok(())
}
