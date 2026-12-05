//! cc-gateway: speaks HiveLink gRPC (with mTLS) to hives and HTTP to the
//! lecturer's Communication Control, which knows nothing but HTTP.
//!
//! A library plus a thin `main`, so tests can run the real server in-process.

mod cc;
mod commands;
pub mod config;
mod identity;
mod registry;
mod service;

use std::{fs, sync::Arc};

use anyhow::Context as _;
use hive_common::shutdown::CancellationToken;
use hive_protocol::hivelink::hive_link_server::HiveLinkServer;
use tokio::net::TcpListener;
use tonic::transport::{
    Certificate, Identity, Server, ServerTlsConfig, server::TcpIncoming,
};
use tracing::info;

use crate::{
    cc::CcClient,
    config::{Config, TlsConfig},
    registry::Registry,
    service::HiveLinkService,
};

/// Binds the configured address and serves until `shutdown` is cancelled.
pub async fn run(config: Config, shutdown: CancellationToken) -> anyhow::Result<()> {
    let tls = tls_from_files(&config.tls)?;
    let listener = TcpListener::bind(config.grpc.listen)
        .await
        .with_context(|| format!("cannot listen on {}", config.grpc.listen))?;
    serve(config, tls, listener, shutdown).await
}

/// Serves HiveLink on `listener` with mutual TLS.
pub async fn serve(
    config: Config, tls: ServerTlsConfig, listener: TcpListener,
    shutdown: CancellationToken,
) -> anyhow::Result<()> {
    let cc = CcClient::new(config.cc.url.clone(), config.cc.request_timeout)?;
    let registry = Arc::new(Registry::new(config.callback.ports()));
    let service =
        HiveLinkService::new(cc, registry, config.callback.clone(), shutdown.clone());

    info!(address = %listener.local_addr()?, cc = %config.cc.url, "HiveLink server started");
    Server::builder()
        .tls_config(tls)?
        .add_service(HiveLinkServer::new(service))
        .serve_with_incoming_shutdown(
            TcpIncoming::from(listener),
            shutdown.cancelled_owned(),
        )
        .await?;
    info!("HiveLink server stopped");
    Ok(())
}

/// Server certificate plus the CA that client certificates must be signed by:
/// with a client CA set, tonic requires a client certificate (mTLS).
pub fn tls_from_files(config: &TlsConfig) -> anyhow::Result<ServerTlsConfig> {
    let read = |path: &str| fs::read(path).with_context(|| format!("cannot read {path}"));
    Ok(ServerTlsConfig::new()
        .identity(Identity::from_pem(read(&config.cert)?, read(&config.key)?))
        .client_ca_root(Certificate::from_pem(read(&config.client_ca)?)))
}
