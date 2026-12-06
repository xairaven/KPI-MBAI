//! The real gateway server in-process, with mutual TLS; Communication Control
//! is replaced by a wiremock HTTP server, hives by test clients.
//!
//! nextest runs every test in its own process at the same time, and the
//! gateway really opens its callback ports, so each test gets its own range,
//! below 32768: ports above are handed out by the kernel for outgoing
//! connections and could be taken by another test meanwhile.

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
    CommandReply, Connect, GatewayMessage, HiveMessage, HiveState, Location, PingReply,
    PingRequest, Telemetry, command, command_reply, gateway_message,
    hive_link_client::HiveLinkClient, hive_message,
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

const REPLY_TIMEOUT: Duration = Duration::from_millis(500);

/// A running gateway plus everything needed to talk to it.
struct Harness {
    address: SocketAddr,
    first_port: u16,
    ca: Authority,
    cc: MockServer,
    shutdown: CancellationToken,
    server: Option<tokio::task::JoinHandle<anyhow::Result<()>>>,
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl Harness {
    async fn start(first_port: u16) -> Self {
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
                first_port,
                last_port: first_port + 9,
                bind: "127.0.0.1".parse().unwrap(),
                reply_timeout: REPLY_TIMEOUT,
            },
        };

        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let shutdown = CancellationToken::new();
        let server =
            tokio::spawn(cc_gateway::serve(config, tls, listener, shutdown.clone()));

        Self {
            address,
            first_port,
            ca,
            cc,
            shutdown,
            server: Some(server),
        }
    }

    /// Starts with CC accepting connections (ping interval in ms).
    async fn with_cc(first_port: u16, ping_interval_ms: u32) -> Self {
        let gateway = Self::start(first_port).await;
        gateway
            .cc_answers(
                "POST",
                "/api/v1/hive/connect",
                ResponseTemplate::new(200)
                    .set_body_json(connect_response(ping_interval_ms)),
            )
            .await;
        gateway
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

    /// What CC does: `POST /api/v1/command` on a hive's callback port.
    async fn send_command(&self, port: u16, body: &Value) -> reqwest::Response {
        reqwest::Client::new()
            .post(format!("http://127.0.0.1:{port}/api/v1/command"))
            .json(body)
            .send()
            .await
            .unwrap()
    }
}

fn connect_response(ping_interval_ms: u32) -> Value {
    json!({
        "ConnectResult": true,
        "OperationalArea": {
            "RadiusKM": 5,
            "InitialLocation": {"Latitude": 48.69719, "Longitude": 38.066_246},
            "InitialHeight": 1, "Speed": 5,
            "TelemetryIntervalMs": 30000, "PingIntervalMs": ping_interval_ms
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

/// How a test hive reacts to the gateway.
#[derive(Clone, Copy)]
struct Behaviour {
    reply_to_commands: bool,
    reply_to_pings: bool,
}

const OBEDIENT: Behaviour = Behaviour {
    reply_to_commands: true,
    reply_to_pings: true,
};

/// Connects hive `hive_id` and plays it in the background: answers commands
/// with its telemetry and pings with a pong, as `behaviour` says. Returns the
/// commands it received.
async fn run_hive(
    gateway: &Harness, hive_id: &'static str, behaviour: Behaviour,
) -> mpsc::UnboundedReceiver<command::Kind> {
    let mut client = gateway.client(hive_id).await;
    let (mut stream, sender) = open_session(&mut client, hive_id).await.unwrap();
    let (commands, received) = mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok(Some(message)) = stream.message().await {
            let reply = match message.kind {
                Some(gateway_message::Kind::Command(command)) => {
                    commands.send(command.kind.clone().unwrap()).unwrap();
                    behaviour.reply_to_commands.then(|| {
                        hive_message::Kind::CommandReply(CommandReply {
                            correlation_id: command.correlation_id,
                            result: Some(command_reply::Result::Telemetry(telemetry(
                                hive_id,
                            ))),
                        })
                    })
                },
                Some(gateway_message::Kind::Ping(_)) => {
                    behaviour.reply_to_pings.then(|| {
                        hive_message::Kind::PingReply(PingReply {
                            status: "OK".into(),
                            timestamp: None,
                        })
                    })
                },
                _ => None,
            };
            if let Some(kind) = reply {
                sender.send(HiveMessage { kind: Some(kind) }).await.unwrap();
            }
        }
    });
    received
}

// ---------- Connect ----------

#[tokio::test]
async fn connect_registers_the_hive_at_cc_with_a_callback_port() {
    let gateway = Harness::with_cc(26_000, 15_000).await;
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
        vec![json!({
            "HiveSchema": "http", "HiveIP": "cc-gateway",
            "HivePort": gateway.first_port, "HiveID": "1"
        })]
    );
}

#[tokio::test]
async fn second_hive_gets_the_next_port() {
    let gateway = Harness::with_cc(26_010, 15_000).await;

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
    let first = u64::from(gateway.first_port);
    assert_eq!(ports, vec![first, first + 1]);
}

#[tokio::test]
async fn certificate_of_another_hive_is_denied() {
    let gateway = Harness::start(26_020).await;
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
    let gateway = Harness::start(26_030).await;
    gateway
        .cc_answers("POST", "/api/v1/hive/connect", ResponseTemplate::new(503))
        .await;
    let mut client = gateway.client("1").await;

    let status = open_session(&mut client, "1").await.unwrap_err();

    assert_eq!(status.code(), Code::Unavailable);
}

// ---------- Telemetry and ping (hive → CC) ----------

#[tokio::test]
async fn telemetry_is_forwarded_to_cc() {
    let gateway = Harness::start(26_040).await;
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
    let gateway = Harness::start(26_050).await;
    gateway
        .cc_answers("POST", "/api/v1/hive/telemetry", ResponseTemplate::new(404))
        .await;
    let mut client = gateway.client("1").await;

    let status = client.send_telemetry(telemetry("1")).await.unwrap_err();

    assert_eq!(status.code(), Code::NotFound);
}

#[tokio::test]
async fn telemetry_for_another_hive_is_denied() {
    let gateway = Harness::start(26_060).await;
    let mut client = gateway.client("1").await;

    let status = client.send_telemetry(telemetry("2")).await.unwrap_err();

    assert_eq!(status.code(), Code::PermissionDenied);
}

#[tokio::test]
async fn ping_answers_only_when_cc_answers() {
    let gateway = Harness::start(26_070).await;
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
    let gateway = Harness::start(26_080).await;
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

// ---------- Commands (CC → hive), request-reply ----------

#[tokio::test]
async fn command_reaches_the_hive_and_cc_gets_its_telemetry() {
    let gateway = Harness::with_cc(26_090, 15_000).await;
    let mut commands = run_hive(&gateway, "1", OBEDIENT).await;

    // Exactly what the lecturer's CC sends.
    let response = gateway
        .send_command(
            gateway.first_port,
            &json!({
                "commandType": "Move",
                "Destination": {"Latitude": 48.71, "Longitude": 38.08},
                "CommandType": 2,
                "Timestamp": "2026-12-05T12:00:00+02:00"
            }),
        )
        .await;

    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({
            "HiveID": "1",
            "Location": {"Latitude": 48.7, "Longitude": 38.0},
            "Speed": 5.0, "Height": 1.0, "State": 2
        })
    );
    let command::Kind::Move(movement) = commands.recv().await.unwrap() else {
        panic!("expected Move");
    };
    let destination = movement.destination.unwrap();
    assert!((destination.latitude - 48.71).abs() < 1e-9);
    assert_eq!(movement.height, None);
}

#[tokio::test]
async fn each_hive_gets_only_its_own_commands() {
    let gateway = Harness::with_cc(26_100, 15_000).await;
    let mut first = run_hive(&gateway, "1", OBEDIENT).await;
    let mut second = run_hive(&gateway, "2", OBEDIENT).await;
    let stop = json!({"commandType": "Stop", "StopImmediately": true, "CommandType": 1});
    let zone = json!({"commandType": "DeleteInterference", "CommandType": 5,
                      "InterferenceId": "5f0c2a52-9d3e-4c0e-9a51-0c1f3b8f6a11"});

    let to_first = gateway.send_command(gateway.first_port, &stop).await;
    let to_second = gateway.send_command(gateway.first_port + 1, &zone).await;

    assert_eq!(
        (to_first.status().as_u16(), to_second.status().as_u16()),
        (200, 200)
    );
    assert!(matches!(first.recv().await, Some(command::Kind::Stop(_))));
    assert!(matches!(
        second.recv().await,
        Some(command::Kind::DeleteInterference(_))
    ));
    assert!(first.try_recv().is_err() && second.try_recv().is_err());
}

#[tokio::test]
async fn silent_hive_gives_cc_a_gateway_timeout() {
    let gateway = Harness::with_cc(26_110, 15_000).await;
    let silent = Behaviour {
        reply_to_commands: false,
        reply_to_pings: true,
    };
    let _commands = run_hive(&gateway, "1", silent).await;

    let response = gateway
        .send_command(gateway.first_port, &json!({"commandType": "GetTelemetry"}))
        .await;

    assert_eq!(response.status(), 504);
}

#[tokio::test]
async fn malformed_command_is_a_bad_request() {
    let gateway = Harness::with_cc(26_120, 15_000).await;
    let _commands = run_hive(&gateway, "1", OBEDIENT).await;

    let response = gateway
        .send_command(gateway.first_port, &json!({"commandType": "Fly"}))
        .await;

    assert_eq!(response.status(), 400);
}

// ---------- Session lifetime, pings (gateway → hive) ----------

/// Waits until nothing listens on `port` any more.
async fn wait_until_closed(port: u16) {
    tokio::time::timeout(Duration::from_secs(5), async {
        while tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .is_ok()
        {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("callback port still open");
}

#[tokio::test]
async fn callback_port_closes_when_the_hive_disconnects() {
    let gateway = Harness::with_cc(26_130, 15_000).await;
    let mut client = gateway.client("1").await;
    let (stream, sender) = open_session(&mut client, "1").await.unwrap();
    assert!(
        tokio::net::TcpStream::connect(("127.0.0.1", gateway.first_port))
            .await
            .is_ok()
    );

    drop((stream, sender, client));

    wait_until_closed(gateway.first_port).await;
}

#[tokio::test]
async fn hive_that_ignores_pings_is_dropped_after_ten() {
    // Pings every 50 ms: ten are missed after about half a second.
    let gateway = Harness::with_cc(26_140, 50).await;
    let mut client = gateway.client("1").await;
    let (mut stream, _keep_open) = open_session(&mut client, "1").await.unwrap();

    let mut pings = 0;
    let ended = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            match stream.message().await {
                Ok(Some(GatewayMessage {
                    kind: Some(gateway_message::Kind::Ping(_)),
                })) => {
                    pings += 1;
                },
                Ok(Some(_)) => {},
                Ok(None) | Err(_) => break,
            }
        }
    })
    .await;

    assert!(ended.is_ok(), "session still open");
    assert_eq!(pings, 10);
    wait_until_closed(gateway.first_port).await;
}

#[tokio::test]
async fn hive_that_answers_pings_stays_connected() {
    let gateway = Harness::with_cc(26_150, 50).await;
    let _commands = run_hive(&gateway, "1", OBEDIENT).await;

    // Twice as long as it takes to drop a silent hive.
    tokio::time::sleep(Duration::from_secs(1)).await;

    let response = gateway
        .send_command(gateway.first_port, &json!({"commandType": "GetTelemetry"}))
        .await;
    assert_eq!(response.status(), 200);
}

#[tokio::test]
async fn shutdown_ends_open_sessions_instead_of_waiting_for_them() {
    let mut gateway = Harness::with_cc(26_160, 15_000).await;
    let mut client = gateway.client("1").await;
    let (mut stream, _keep_open) = open_session(&mut client, "1").await.unwrap();
    stream.message().await.unwrap(); // ConnectAck

    gateway.shutdown.cancel();

    // The server finishes although the hive never closed its stream…
    let server = gateway.server.take().unwrap();
    let stopped = tokio::time::timeout(Duration::from_secs(5), server).await;
    assert!(stopped.is_ok(), "gateway still waits for the session");
    // …and the hive sees its session end, so it can reconnect elsewhere.
    assert!(!matches!(stream.message().await, Ok(Some(_))));
    wait_until_closed(gateway.first_port).await;
}
