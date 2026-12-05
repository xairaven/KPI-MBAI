//! HiveMind emulator: a drone swarm talking to the lecturer's Communication
//! Control through cc-gateway.
//!
//! A library plus a thin `main`, so tests can run the real hive in-process.

mod api;
pub mod config;
mod link;
mod session;
pub mod state;

use anyhow::{Context as _, bail};
use hive_common::shutdown::CancellationToken;
use tokio::net::TcpListener;
use tracing::info;

use crate::{
    config::{Config, LinkConfig},
    link::Gateway,
    state::{Hive, SharedHive},
};

/// Runs the hive until `shutdown` is cancelled.
pub async fn run(config: Config, shutdown: CancellationToken) -> anyhow::Result<()> {
    let hive = SharedHive::new(Hive::new(
        config.hive.id.clone(),
        config.hive.initial_location.map(Into::into),
    ));
    run_with(config, hive, shutdown).await
}

/// Like [`run`], with a state the caller can watch (tests).
pub async fn run_with(
    config: Config, hive: SharedHive, shutdown: CancellationToken,
) -> anyhow::Result<()> {
    let gateway = match &config.link {
        LinkConfig::Grpc { gateway } => Gateway::new(gateway)?,
        LinkConfig::Http { .. } => bail!("the direct HTTP mode is not implemented yet"),
    };
    let listener = TcpListener::bind(config.api.listen)
        .await
        .with_context(|| format!("cannot listen on {}", config.api.listen))?;
    info!(api = %listener.local_addr()?, "hive started");

    let api = tokio::spawn(api::serve(listener, hive.clone(), shutdown.clone()));
    session::run(&config, gateway, hive, shutdown).await;
    api.await??;
    info!("hive stopped");
    Ok(())
}
