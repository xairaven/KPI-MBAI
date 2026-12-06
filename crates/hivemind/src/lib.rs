//! HiveMind emulator: a drone swarm talking to the lecturer's Communication
//! Control through cc-gateway.
//!
//! A library plus a thin `main`, so tests can run the real hive in-process.

mod api;
mod avoidance;
mod commands;
pub mod config;
mod geo;
mod link;
mod metrics;
mod movement;
mod session;
pub mod state;
mod telemetry;

use anyhow::Context as _;
use hive_common::shutdown::CancellationToken;
use tokio::net::TcpListener;
use tracing::{Instrument as _, Span, info};

use crate::{
    config::{Config, LinkConfig},
    link::{Link, grpc::Gateway, http::Direct},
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
    // The API first: in the HTTP mode CC is told its actual port.
    let listener = TcpListener::bind(config.api.listen)
        .await
        .with_context(|| format!("cannot listen on {}", config.api.listen))?;
    let port = listener.local_addr()?.port();
    let link = match &config.link {
        LinkConfig::Grpc { gateway } => Link::Grpc(Box::new(Gateway::new(gateway)?)),
        LinkConfig::Http { cc } => Link::Http(Direct::new(cc, port)?),
    };
    hive.update(|hive| hive.avoidance.margin_km = config.avoidance.margin_km);
    let _gauges = metrics::observe(&hive);
    let accept_commands = matches!(link, Link::Http(_));
    // "Send the telemetry now": from the API and GetTelemetry to the session.
    let (trigger, requests) = telemetry::channel();
    info!(api = %listener.local_addr()?, transport = if accept_commands { "http" } else { "grpc" }, "hive started");

    // A spawned task does not inherit the span; pass it on explicitly.
    let api = tokio::spawn(
        api::serve(
            listener,
            hive.clone(),
            trigger.clone(),
            accept_commands,
            shutdown.clone(),
        )
        .instrument(Span::current()),
    );
    let movement = tokio::spawn(
        movement::run(hive.clone(), config.movement.tick, shutdown.clone())
            .instrument(Span::current()),
    );
    session::run(&config, link, hive, trigger, requests, shutdown).await;
    movement.await?;
    api.await??;
    info!("hive stopped");
    Ok(())
}
