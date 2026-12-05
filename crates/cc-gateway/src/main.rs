//! cc-gateway binary.

use cc_gateway::config::Config;
use hive_common::{
    observability::{self, Service},
    shutdown,
};

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let config = Config::load()?;
    let _observability = observability::init(&Service {
        name: "cc-gateway",
        version: env!("CARGO_PKG_VERSION"),
        instance: config.callback.host.clone(),
    });

    cc_gateway::run(config, shutdown::on_signal()).await
}
