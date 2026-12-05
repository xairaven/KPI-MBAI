//! HiveMind binary.

use hive_common::{
    observability::{self, Service},
    shutdown,
};
use hivemind::config::Config;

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

    let hive_id = config.hive.id.clone();
    let span = tracing::info_span!("hive", %hive_id);
    tracing::Instrument::instrument(hivemind::run(config, shutdown::on_signal()), span)
        .await
}
