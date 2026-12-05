//! A real TLS handshake through tonic: the server accepts only clients with a
//! certificate signed by our CA.
//!
//! The gRPC health service (`grpc.health.v1`) stands in for HiveLink here; the
//! TLS layer under it is the same.

#![allow(
    clippy::unwrap_used,
    reason = "test helpers: a failed setup should fail the test"
)]

use std::net::SocketAddr;

use hive_certs::{Authority, Pem};
use tokio::net::TcpListener;
use tonic::transport::{
    Certificate, Channel, ClientTlsConfig, Identity, Server, ServerTlsConfig,
    server::TcpIncoming,
};
use tonic_health::pb::{HealthCheckRequest, health_client::HealthClient};

/// Starts a TLS server that requires client certificates signed by `ca`.
async fn start_server(ca: &Authority) -> SocketAddr {
    let server = ca.server("gateway", &["localhost".into()]).unwrap();
    let tls = ServerTlsConfig::new()
        .identity(Identity::from_pem(&server.cert, &server.key))
        .client_ca_root(Certificate::from_pem(ca.cert_pem()));
    let (_, health) = tonic_health::server::health_reporter();

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(
        Server::builder()
            .tls_config(tls)
            .unwrap()
            .add_service(health)
            .serve_with_incoming(TcpIncoming::from(listener)),
    );
    address
}

/// Connects trusting `ca`, optionally presenting `identity`, and asks for health.
async fn check(
    address: SocketAddr, ca: &Authority, identity: Option<&Pem>,
) -> Result<(), String> {
    let mut tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(ca.cert_pem()))
        .domain_name("localhost");
    if let Some(pem) = identity {
        tls = tls.identity(Identity::from_pem(&pem.cert, &pem.key));
    }
    let channel = Channel::from_shared(format!("https://localhost:{}", address.port()))
        .unwrap()
        .tls_config(tls)
        .map_err(|error| error.to_string())?
        .connect()
        .await
        .map_err(|error| format!("{error:?}"))?;

    HealthClient::new(channel)
        .check(HealthCheckRequest {
            service: String::new(),
        })
        .await
        .map(|_| ())
        .map_err(|status| status.to_string())
}

#[tokio::test]
async fn client_signed_by_our_ca_is_accepted() {
    let (ca, _) = Authority::generate("Test CA").unwrap();
    let address = start_server(&ca).await;
    let hive = ca.client("1").unwrap();

    check(address, &ca, Some(&hive)).await.unwrap();
}

#[tokio::test]
async fn client_without_certificate_is_rejected() {
    let (ca, _) = Authority::generate("Test CA").unwrap();
    let address = start_server(&ca).await;

    assert!(check(address, &ca, None).await.is_err());
}

#[tokio::test]
async fn client_signed_by_another_ca_is_rejected() {
    let (ca, _) = Authority::generate("Test CA").unwrap();
    let (stranger_ca, _) = Authority::generate("Stranger CA").unwrap();
    let address = start_server(&ca).await;
    let stranger = stranger_ca.client("1").unwrap();

    assert!(check(address, &ca, Some(&stranger)).await.is_err());
}

#[tokio::test]
async fn server_of_another_ca_is_not_trusted() {
    let (ca, _) = Authority::generate("Test CA").unwrap();
    let (other_ca, _) = Authority::generate("Other CA").unwrap();
    let address = start_server(&other_ca).await;
    let hive = ca.client("1").unwrap();

    // The hive trusts only `ca`, so it refuses the server before sending anything.
    assert!(check(address, &ca, Some(&hive)).await.is_err());
}
