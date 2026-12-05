//! HiveMind emulator.

mod config;

use hive_common::{
    observability::{self, Service},
    shutdown::{self, CancellationToken},
};
use tracing::info;

use crate::config::{Config, LinkConfig};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Before observability: the hive ID names this instance in the telemetry.
    // A bad config is reported to stderr by anyhow.
    let config = Config::load()?;
    let _observability = observability::init(&Service {
        name: "hivemind",
        version: env!("CARGO_PKG_VERSION"),
        instance: config.hive.id.clone(),
    });

    run(config, shutdown::on_signal()).await;
    Ok(())
}

#[tracing::instrument(name = "hive", skip_all, fields(hive_id = %config.hive.id))]
async fn run(config: Config, shutdown: CancellationToken) {
    let transport = match &config.link {
        LinkConfig::Grpc { gateway } => format!("grpc via {}", gateway.url),
        LinkConfig::Http { cc } => format!("http to {}", cc.url),
    };
    info!(%transport, api = %config.api.listen, "hive started");

    shutdown.cancelled().await;
    info!("hive stopped");
}
