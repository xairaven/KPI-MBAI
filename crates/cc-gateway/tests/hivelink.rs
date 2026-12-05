//! The real gateway server in-process, with mutual TLS; Communication Control
//! is replaced by a wiremock HTTP server.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a failed setup should fail the test"
)]

use std::{net::SocketAddr, time::Duration};

use cc_gateway::config::{CallbackConfig, CcConfig, Config, GrpcConfig, TlsConfig};
use hive_certs::{Authority, Pem};
use hive_common::shutdown::CancellationToken;
use hive_protocol::hivelink::{
    Connect, GatewayMessage, HiveMessage, HiveState, Location, PingRequest, Telemetry,
    gateway_message, hive_link_client::HiveLinkClient, hive_message,
};
use serde_json::{Value, json};
use tokio::{net::TcpListener, sync::mpsc};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{
    Code, Streaming,
    transport::{Certificate, Channel, ClientTlsConfig, Identity, ServerTlsConfig},
};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const FIRST_PORT: u16 = 46_000;

/// A running gateway plus everything needed to talk to it.
struct Harness {
    address: SocketAddr,
    ca: Authority,
    cc: MockServer,
    shutdown: CancellationToken,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl Harness {
    async fn start() -> Self {
        let (ca, _) = Authority::generate("Test CA").unwrap();
        let server = ca.server("gateway", &["localhost".into()]).unwrap();
        let tls = ServerTlsConfig::new()
            .identity(Identity::from_pem(&server.cert, &server.key))
            .client_ca_root(Certificate::from_pem(ca.cert_pem()));

        let cc = MockServer::start().await;
        let config = Config {
            grpc: GrpcConfig {
                listen: "127.0.0.1:0".parse().unwrap(),
            },
            // Not read by `serve`, which gets the TLS config directly.
            tls: TlsConfig {
                cert: String::new(),
                key: String::new(),
                client_ca: String::new(),
            },
            cc: CcConfig {
                url: cc.uri().parse().unwrap(),
                request_timeout: Duration::from_secs(2),
            },
            callback: CallbackConfig {
                scheme: "http".into(),
                host: "cc-gateway".into(),
                first_port: FIRST_PORT,
                last_port: FIRST_PORT + 9,
            },
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        tokio::spawn(cc_gateway::serve(config, tls, listener, shutdown.clone()));

        Self {
            address,
            ca,
            cc,
            shutdown,
        }
    }

    /// A HiveLink client with the client certificate of `hive_id`.
    async fn client(&self, hive_id: &str) -> HiveLinkClient<Channel> {
        let Pem { cert, key } = self.ca.client(hive_id).unwrap();
        let tls = ClientTlsConfig::new()
            .ca_certificate(Certificate::from_pem(self.ca.cert_pem()))
            .identity(Identity::from_pem(cert, key))
            .domain_name("localhost");
        let channel =
            Channel::from_shared(format!("https://localhost:{}", self.address.port()))
                .unwrap()
                .tls_config(tls)
                .unwrap()
                .connect()
                .await
                .unwrap();
        HiveLinkClient::new(channel)
    }

    async fn cc_answers(&self, verb: &str, route: &str, response: ResponseTemplate) {
        Mock::given(method(verb))
            .and(path(route))
            .respond_with(response)
            .mount(&self.cc)
            .await;
    }

    /// Bodies of the requests CC received on `route`.
    async fn cc_received(&self, route: &str) -> Vec<Value> {
        self.cc
            .received_requests()
            .await
            .unwrap()
            .into_iter()
            .filter(|request| request.url.path() == route)
            .map(|request| request.body_json().unwrap())
            .collect()
    }
}

fn connect_response() -> Value {
    json!({
        "ConnectResult": true,
        "OperationalArea": {
            "RadiusKM": 5,
            "InitialLocation": {"Latitude": 48.69719, "Longitude": 38.066_246},
            "InitialHeight": 1, "Speed": 5,
            "TelemetryIntervalMs": 30000, "PingIntervalMs": 15000
        },
        "Interferences": [{
            "Id": "5f0c2a52-9d3e-4c0e-9a51-0c1f3b8f6a11",
            "RadiusKM": 1.5,
            "Location": {"Latitude": 48.7, "Longitude": 38.07},
            "CreatedAt": "2026-12-05T10:00:00Z"
        }]
    })
}

/// Opens a session and sends `Connect`; returns the stream from the gateway
/// and the sender that keeps the session open.
async fn open_session(
    client: &mut HiveLinkClient<Channel>, hive_id: &str,
) -> Result<(Streaming<GatewayMessage>, mpsc::Sender<HiveMessage>), tonic::Status> {
    let (sender, receiver) = mpsc::channel(8);
    sender
        .send(HiveMessage {
            kind: Some(hive_message::Kind::Connect(Connect {
                hive_id: hive_id.into(),
                version: "test".into(),
            })),
        })
        .await
        .unwrap();
    let response = client.session(ReceiverStream::new(receiver)).await?;
    Ok((response.into_inner(), sender))
}

fn telemetry(hive_id: &str) -> Telemetry {
    Telemetry {
        hive_id: hive_id.into(),
        location: Some(Location {
            latitude: 48.7,
            longitude: 38.0,
        }),
        speed: 5.0,
        height: 1.0,
        state: HiveState::Move.into(),
        timestamp: None,
    }
}

#[tokio::test]
async fn connect_registers_the_hive_at_cc_with_a_callback_port() {
    let gateway = Harness::start().await;
    gateway
        .cc_answers(
            "POST",
            "/api/v1/hive/connect",
            ResponseTemplate::new(200).set_body_json(connect_response()),
        )
        .await;
    let mut client = gateway.client("1").await;

    let (mut stream, _keep_open) = open_session(&mut client, "1").await.unwrap();
    let first = stream.message().await.unwrap().unwrap();

    let Some(gateway_message::Kind::ConnectAck(ack)) = first.kind else {
        panic!("expected ConnectAck, got {first:?}");
    };
    let area = ack.area.unwrap();
    assert!((area.radius_km - 5.0).abs() < f64::EPSILON);
    assert_eq!(area.telemetry_interval_ms, 30_000);
    assert_eq!(ack.interferences.len(), 1);

    let requests = gateway.cc_received("/api/v1/hive/connect").await;
    assert_eq!(
        requests,
        vec![
            json!({"HiveSchema": "http", "HiveIP": "cc-gateway", "HivePort": FIRST_PORT, "HiveID": "1"})
        ]
    );
}

#[tokio::test]
async fn second_hive_gets_the_next_port() {
    let gateway = Harness::start().await;
    gateway
        .cc_answers(
            "POST",
            "/api/v1/hive/connect",
            ResponseTemplate::new(200).set_body_json(connect_response()),
        )
        .await;

    let (_first, _keep_first) = open_session(&mut gateway.client("1").await, "1")
        .await
        .unwrap();
    let (_second, _keep_second) = open_session(&mut gateway.client("2").await, "2")
        .await
        .unwrap();

    let ports: Vec<_> = gateway
        .cc_received("/api/v1/hive/connect")
        .await
        .iter()
        .map(|request| request["HivePort"].as_u64().unwrap())
        .collect();
    assert_eq!(
        ports,
        vec![u64::from(FIRST_PORT), u64::from(FIRST_PORT) + 1]
    );
}

#[tokio::test]
async fn certificate_of_another_hive_is_denied() {
    let gateway = Harness::start().await;
    let mut client = gateway.client("1").await;

    let status = open_session(&mut client, "2").await.unwrap_err();

    assert_eq!(status.code(), Code::PermissionDenied);
    assert_eq!(
        gateway.cc_received("/api/v1/hive/connect").await,
        Vec::<Value>::new()
    );
}

#[tokio::test]
async fn connect_when_cc_is_down_is_unavailable() {
    let gateway = Harness::start().await;
    gateway
        .cc_answers("POST", "/api/v1/hive/connect", ResponseTemplate::new(503))
        .await;
    let mut client = gateway.client("1").await;

    let status = open_session(&mut client, "1").await.unwrap_err();

    assert_eq!(status.code(), Code::Unavailable);
}

#[tokio::test]
async fn telemetry_is_forwarded_to_cc() {
    let gateway = Harness::start().await;
    gateway
        .cc_answers(
            "POST",
            "/api/v1/hive/telemetry",
            ResponseTemplate::new(200)
                .set_body_json(json!({"Timestamp": "2026-12-05T10:00:00Z"})),
        )
        .await;
    let mut client = gateway.client("1").await;

    let ack = client
        .send_telemetry(telemetry("1"))
        .await
        .unwrap()
        .into_inner();

    assert_eq!(ack.timestamp.unwrap().seconds, 1_796_464_800);
    let requests = gateway.cc_received("/api/v1/hive/telemetry").await;
    assert_eq!(
        requests,
        vec![json!({
            "HiveID": "1",
            "Location": {"Latitude": 48.7, "Longitude": 38.0},
            "Speed": 5.0, "Height": 1.0, "State": 2
        })]
    );
}

#[tokio::test]
async fn telemetry_of_a_hive_cc_does_not_know_is_not_found() {
    let gateway = Harness::start().await;
    gateway
        .cc_answers("POST", "/api/v1/hive/telemetry", ResponseTemplate::new(404))
        .await;
    let mut client = gateway.client("1").await;

    let status = client.send_telemetry(telemetry("1")).await.unwrap_err();

    assert_eq!(status.code(), Code::NotFound);
}

#[tokio::test]
async fn telemetry_for_another_hive_is_denied() {
    let gateway = Harness::start().await;
    let mut client = gateway.client("1").await;

    let status = client.send_telemetry(telemetry("2")).await.unwrap_err();

    assert_eq!(status.code(), Code::PermissionDenied);
}

#[tokio::test]
async fn ping_answers_only_when_cc_answers() {
    let gateway = Harness::start().await;
    let mut client = gateway.client("1").await;
    let ping = || PingRequest {
        hive_id: "1".into(),
        timestamp: None,
    };

    // No mock mounted yet: wiremock answers 404, i.e. CC "does not work".
    assert_eq!(
        client.ping(ping()).await.unwrap_err().code(),
        Code::NotFound
    );

    gateway
        .cc_answers("GET", "/api/v1/client/area", ResponseTemplate::new(200))
        .await;
    let reply = client.ping(ping()).await.unwrap().into_inner();
    assert_eq!(reply.status, "OK");
}

#[tokio::test]
async fn ping_when_cc_fails_is_unavailable() {
    let gateway = Harness::start().await;
    gateway
        .cc_answers("GET", "/api/v1/client/area", ResponseTemplate::new(500))
        .await;
    let mut client = gateway.client("1").await;

    let status = client
        .ping(PingRequest {
            hive_id: "1".into(),
            timestamp: None,
        })
        .await
        .unwrap_err();

    assert_eq!(status.code(), Code::Unavailable);
}
