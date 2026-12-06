//! The real hive against the real gateway, in-process, over mutual TLS;
//! Communication Control is a wiremock HTTP server.
//!
//! Every test has its own callback port range: nextest runs tests in
//! parallel processes and the gateway really opens those ports.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    reason = "test helpers: a failed setup should fail the test"
)]

use std::{fs, net::SocketAddr, time::Duration};

use cc_gateway::config::{self as gateway_config};
use hive_certs::Authority;
use hive_common::shutdown::CancellationToken;
use hive_protocol::cc::HiveState;
use hivemind::{
    config::{
        ApiConfig, AvoidanceConfig, Config, Coordinates, GatewayConfig, HiveConfig,
        LinkConfig, MovementConfig, Overrides, RetryConfig, TlsConfig,
    },
    state::{Connection, Hive, SharedHive},
};
use serde_json::{Value, json};
use tempfile::TempDir;
use tokio::net::TcpListener;
use tonic::transport::{Certificate, Identity, ServerTlsConfig};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const START: Coordinates = Coordinates {
    latitude: 48.7195,
    longitude: 38.0927,
};

/// CA, certificates on disk, a mocked CC and the address the gateway uses.
struct World {
    ca: Authority,
    certs: TempDir,
    cc: MockServer,
    gateway: SocketAddr,
    first_port: u16,
    shutdown: CancellationToken,
}

impl Drop for World {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl World {
    /// Everything except the running gateway (see [`World::start_gateway`]).
    async fn new(first_port: u16) -> Self {
        let (ca, _) = Authority::generate("Test CA").unwrap();
        let certs = tempfile::tempdir().unwrap();
        fs::write(certs.path().join("ca.pem"), ca.cert_pem()).unwrap();
        let hive = ca.client("1").unwrap();
        fs::write(certs.path().join("hive-1.pem"), hive.cert).unwrap();
        fs::write(certs.path().join("hive-1.key"), hive.key).unwrap();

        // A fixed port for the gateway, so a test can start it later. Below
        // 32768: ports above are handed out by the kernel for outgoing
        // connections and could be taken by another test meanwhile.
        let gateway: SocketAddr =
            format!("127.0.0.1:{}", first_port + 500).parse().unwrap();

        let cc = MockServer::start().await;
        Self {
            ca,
            certs,
            cc,
            gateway,
            first_port,
            shutdown: CancellationToken::new(),
        }
    }

    /// With CC accepting hives and answering pings every `ping_interval_ms`.
    async fn running(first_port: u16, ping_interval_ms: u32) -> Self {
        let world = Self::new(first_port).await;
        world.cc_accepts_connections(ping_interval_ms).await;
        world
            .cc_answers("GET", "/api/v1/client/area", ResponseTemplate::new(200))
            .await;
        world.cc_takes_telemetry().await;
        world.start_gateway().await;
        world
    }

    async fn cc_takes_telemetry(&self) {
        let ack = json!({"Timestamp": "2026-12-06T10:00:00Z"});
        self.cc_answers(
            "POST",
            "/api/v1/hive/telemetry",
            ResponseTemplate::new(200).set_body_json(ack),
        )
        .await;
    }

    /// The hive's API port (the gateway's callback ports are
    /// `first_port..first_port + 9`, the gateway itself `first_port + 500`).
    const fn api_port(&self) -> u16 {
        self.first_port + 1000
    }

    /// Bodies of the telemetry CC received.
    async fn cc_telemetry(&self) -> Vec<Value> {
        let requests = self.cc.received_requests().await.unwrap();
        requests
            .iter()
            .filter(|request| request.url.path() == "/api/v1/hive/telemetry")
            .map(|request| request.body_json().unwrap())
            .collect()
    }

    async fn start_gateway(&self) {
        let server = self.ca.server("gateway", &["localhost".into()]).unwrap();
        let tls = ServerTlsConfig::new()
            .identity(Identity::from_pem(&server.cert, &server.key))
            .client_ca_root(Certificate::from_pem(self.ca.cert_pem()));
        let config = gateway_config::Config {
            grpc: gateway_config::GrpcConfig {
                listen: self.gateway,
            },
            tls: gateway_config::TlsConfig {
                cert: String::new(),
                key: String::new(),
                client_ca: String::new(),
            },
            cc: gateway_config::CcConfig {
                url: self.cc.uri().parse().unwrap(),
                request_timeout: Duration::from_secs(2),
            },
            callback: gateway_config::CallbackConfig {
                scheme: "http".into(),
                host: "cc-gateway".into(),
                first_port: self.first_port,
                last_port: self.first_port + 9,
                bind: "127.0.0.1".parse().unwrap(),
                reply_timeout: Duration::from_secs(2),
            },
        };
        let listener = TcpListener::bind(self.gateway).await.unwrap();
        tokio::spawn(cc_gateway::serve(
            config,
            tls,
            listener,
            self.shutdown.clone(),
        ));
    }

    /// Starts hive `id` (with the certificate of hive 1) and returns its state.
    fn start_hive(&self, id: &str) -> SharedHive {
        self.start_hive_with(id, Overrides::default())
    }

    fn start_hive_with(&self, id: &str, overrides: Overrides) -> SharedHive {
        self.start(self.hive_config(id, overrides))
    }

    fn start(&self, config: Config) -> SharedHive {
        let id = config.hive.id.clone();
        let hive = SharedHive::new(Hive::new(id, Some(START.into())));
        let (state, shutdown) = (hive.clone(), self.shutdown.clone());
        tokio::spawn(async move {
            // Otherwise a hive that cannot start (e.g. its port is taken)
            // only shows up as a timeout.
            if let Err(error) = hivemind::run_with(config, state, shutdown).await {
                eprintln!("hive stopped: {error:#}");
            }
        });
        hive
    }

    fn hive_config(&self, id: &str, overrides: Overrides) -> Config {
        let file =
            |name: &str| self.certs.path().join(name).to_string_lossy().into_owned();
        Config {
            hive: HiveConfig {
                id: id.into(),
                initial_location: Some(START),
            },
            link: LinkConfig::Grpc {
                gateway: GatewayConfig {
                    url: format!("https://localhost:{}", self.gateway.port())
                        .parse()
                        .unwrap(),
                    tls: TlsConfig {
                        ca: file("ca.pem"),
                        cert: file("hive-1.pem"),
                        key: file("hive-1.key"),
                        domain: None,
                    },
                },
            },
            api: ApiConfig {
                listen: format!("127.0.0.1:{}", self.api_port()).parse().unwrap(),
            },
            retry: RetryConfig {
                min_delay: Duration::from_millis(50),
                max_delay: Duration::from_millis(200),
            },
            movement: MovementConfig {
                tick: Duration::from_millis(50),
            },
            avoidance: AvoidanceConfig::default(),
            overrides,
        }
    }

    async fn cc_accepts_connections(&self, ping_interval_ms: u32) {
        let body = json!({
            "ConnectResult": true,
            "OperationalArea": {
                "RadiusKM": 5,
                "InitialLocation": {"Latitude": 48.69719, "Longitude": 38.066_246},
                "InitialHeight": 1, "Speed": 5,
                "TelemetryIntervalMs": 30000, "PingIntervalMs": ping_interval_ms
            },
            "Interferences": []
        });
        self.cc_answers(
            "POST",
            "/api/v1/hive/connect",
            ResponseTemplate::new(200).set_body_json(body),
        )
        .await;
    }

    async fn cc_answers(&self, verb: &str, route: &str, response: ResponseTemplate) {
        Mock::given(method(verb))
            .and(path(route))
            .respond_with(response)
            .mount(&self.cc)
            .await;
    }

    async fn cc_requests(&self, route: &str) -> usize {
        let requests = self.cc.received_requests().await.unwrap();
        requests
            .iter()
            .filter(|request| request.url.path() == route)
            .count()
    }
}

/// Waits until the hive's state satisfies `condition`.
async fn wait_for(
    hive: &SharedHive, what: &str, condition: impl Fn(&Hive) -> bool + Sync,
) {
    let reached = tokio::time::timeout(Duration::from_secs(10), async {
        while !condition(&hive.snapshot()) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(
        reached.is_ok(),
        "timed out waiting for {what}: {:?}",
        hive.snapshot()
    );
}

#[tokio::test]
async fn hive_keeps_trying_until_the_gateway_appears() {
    let world = World::new(27_000).await;
    world.cc_accepts_connections(15_000).await;
    let hive = world.start_hive("1");

    // HM-1: no gateway yet, the hive keeps trying.
    tokio::time::sleep(Duration::from_millis(700)).await;
    assert_eq!(hive.snapshot().connection, Connection::Connecting);

    world.start_gateway().await;

    wait_for(&hive, "connection", |hive| {
        hive.connection == Connection::Connected
    })
    .await;
    // HM-2: the initial state from CC is stored.
    let state = hive.snapshot();
    let area = state.area.unwrap();
    assert!((area.radius_km - 5.0).abs() < f64::EPSILON);
    assert!((state.height - 1.0).abs() < f64::EPSILON);
    assert_eq!(state.position, Some(START.into()));
}

#[tokio::test]
async fn hive_stays_connected_while_pings_go_both_ways() {
    // Both sides ping every 50 ms.
    let world = World::running(27_010, 50).await;
    let hive = world.start_hive("1");
    wait_for(&hive, "connection", |hive| {
        hive.connection == Connection::Connected
    })
    .await;

    // Long enough for ten pings to be missed, were they missed.
    tokio::time::sleep(Duration::from_secs(1)).await;

    let state = hive.snapshot();
    assert_eq!(
        (state.connection, state.connections, state.failed_pings),
        (Connection::Connected, 1, 0)
    );
    assert!(world.cc_requests("/api/v1/client/area").await >= 10);
}

#[tokio::test]
async fn silent_cc_puts_the_hive_into_error_and_it_reconnects() {
    let world = World::new(27_020).await;
    // CC accepts the first connection only, and never answers pings.
    let body = json!({
        "ConnectResult": true,
        "OperationalArea": {
            "RadiusKM": 5, "InitialLocation": {"Latitude": 48.7, "Longitude": 38.0},
            "InitialHeight": 1, "Speed": 5,
            "TelemetryIntervalMs": 30000, "PingIntervalMs": 30
        },
        "Interferences": []
    });
    Mock::given(method("POST"))
        .and(path("/api/v1/hive/connect"))
        .respond_with(ResponseTemplate::new(200).set_body_json(&body))
        .up_to_n_times(1)
        .mount(&world.cc)
        .await;
    world
        .cc_answers("GET", "/api/v1/client/area", ResponseTemplate::new(500))
        .await;
    world.cc_takes_telemetry().await;
    world.start_gateway().await;
    let hive = world.start_hive("1");

    // HM-9: ten failed pings → Error; reconnecting fails while CC refuses.
    wait_for(&hive, "Error", |hive| hive.connection == Connection::Error).await;
    assert_eq!(hive.snapshot().reported_state(), HiveState::Error);

    // CC is back: the hive connects again.
    world.cc_accepts_connections(15_000).await;
    wait_for(&hive, "reconnection", |hive| hive.connections == 2).await;
    assert_eq!(hive.snapshot().connection, Connection::Connected);
}

#[tokio::test]
async fn command_from_cc_is_answered_with_the_hives_telemetry() {
    let world = World::running(27_030, 15_000).await;
    let hive = world.start_hive("1");
    wait_for(&hive, "connection", |hive| {
        hive.connection == Connection::Connected
    })
    .await;

    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{}/api/v1/command",
            world.first_port
        ))
        .json(&json!({"commandType": "GetTelemetry"}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.unwrap(),
        json!({
            "HiveID": "1",
            "Location": {"Latitude": START.latitude, "Longitude": START.longitude},
            "Speed": 0.0, "Height": 1.0, "State": 1
        })
    );
}

#[tokio::test]
async fn hive_with_a_foreign_certificate_is_never_registered() {
    let world = World::running(27_040, 15_000).await;
    // Hive "2" presents the certificate of hive "1".
    let hive = world.start_hive("2");

    tokio::time::sleep(Duration::from_secs(1)).await;

    assert_eq!(hive.snapshot().connection, Connection::Connecting);
    assert_eq!(world.cc_requests("/api/v1/hive/connect").await, 0);
}

#[tokio::test]
async fn move_command_flies_the_hive_to_the_destination_and_stops_it() {
    let world = World::running(27_050, 15_000).await;
    // 3600 km/h = 1 km/s, so the test does not wait for minutes.
    let fast = Overrides {
        speed: Some(3600.0),
        ..Overrides::default()
    };
    let hive = world.start_hive_with("1", fast);
    wait_for(&hive, "connection", |hive| {
        hive.connection == Connection::Connected
    })
    .await;
    let destination = json!({"Latitude": 48.722, "Longitude": 38.095}); // ~300 m away

    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{}/api/v1/command",
            world.first_port
        ))
        .json(
            &json!({"commandType": "Move", "Destination": destination, "CommandType": 2}),
        )
        .send()
        .await
        .unwrap();

    // HM-5: the answer already says Move.
    assert_eq!(response.json::<Value>().await.unwrap()["State"], json!(2));
    // It arrives exactly at the destination and stops (HM-6 semantics).
    wait_for(&hive, "arrival", |hive| {
        hive.motion == hivemind::state::Motion::Stop
    })
    .await;
    let state = hive.snapshot();
    let position = state.position.unwrap();
    assert!((position.latitude - 48.722).abs() < 1e-9);
    assert!((position.longitude - 38.095).abs() < 1e-9);
    assert_eq!(state.reported_state(), HiveState::Stop);
}

// ---------- Telemetry (HM-3, HM-7) ----------

#[tokio::test]
async fn telemetry_goes_to_cc_on_schedule() {
    let world = World::running(27_060, 15_000).await;
    let often = Overrides {
        telemetry_interval: Some(Duration::from_millis(100)),
        ..Overrides::default()
    };
    let hive = world.start_hive_with("1", often);
    wait_for(&hive, "connection", |hive| {
        hive.connection == Connection::Connected
    })
    .await;

    tokio::time::sleep(Duration::from_secs(1)).await;

    let telemetry = world.cc_telemetry().await;
    assert!(
        telemetry.len() >= 8,
        "only {} telemetry messages",
        telemetry.len()
    );
    assert_eq!(
        telemetry[0],
        json!({
            "HiveID": "1",
            "Location": {"Latitude": START.latitude, "Longitude": START.longitude},
            "Speed": 0.0, "Height": 1.0, "State": 1
        })
    );
}

#[tokio::test]
async fn cc_forgetting_the_hive_makes_it_connect_again() {
    let world = World::running(27_070, 15_000).await;
    // The first telemetry is answered 404, as by a restarted CC.
    Mock::given(method("POST"))
        .and(path("/api/v1/hive/telemetry"))
        .respond_with(ResponseTemplate::new(404))
        .up_to_n_times(1)
        .with_priority(1)
        .mount(&world.cc)
        .await;
    let hive = world.start_hive("1");

    wait_for(&hive, "reconnection", |hive| hive.connections == 2).await;

    // Not an Error: the link was fine, CC simply forgot the hive.
    assert_eq!(hive.snapshot().connection, Connection::Connected);
    assert_eq!(world.cc_requests("/api/v1/hive/connect").await, 2);
}

#[tokio::test]
async fn local_trigger_sends_telemetry_now() {
    let world = World::running(27_080, 15_000).await;
    let hive = world.start_hive("1");
    wait_for(&hive, "connection", |hive| {
        hive.connection == Connection::Connected
    })
    .await;
    // The immediate first one; the next scheduled one is 30 s away.
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = world.cc_telemetry().await.len();

    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{}/api/v1/telemetry",
            world.api_port()
        ))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 200);
    assert_eq!(
        response.json::<Value>().await.unwrap()["HiveID"],
        json!("1")
    );
    assert_eq!(world.cc_telemetry().await.len(), before + 1);
}

#[tokio::test]
async fn get_telemetry_command_also_sends_it_to_cc() {
    let world = World::running(27_090, 15_000).await;
    let hive = world.start_hive("1");
    wait_for(&hive, "connection", |hive| {
        hive.connection == Connection::Connected
    })
    .await;
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = world.cc_telemetry().await.len();

    let response = reqwest::Client::new()
        .post(format!(
            "http://127.0.0.1:{}/api/v1/command",
            world.first_port
        ))
        .json(&json!({"commandType": "GetTelemetry"}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);

    let sent = tokio::time::timeout(Duration::from_secs(5), async {
        while world.cc_telemetry().await.len() <= before {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
    assert!(sent.is_ok(), "GetTelemetry did not send telemetry to CC");
}

/// A hive config that dials the gateway by IP, checking its certificate
/// against `domain` (if any).
fn by_ip(world: &World, domain: Option<&str>) -> Config {
    let mut config = world.hive_config("1", Overrides::default());
    if let LinkConfig::Grpc { gateway } = &mut config.link {
        gateway.url = format!("https://127.0.0.1:{}", world.gateway.port())
            .parse()
            .unwrap();
        gateway.tls.domain = domain.map(str::to_owned);
    }
    config
}

#[tokio::test]
async fn hive_reaches_the_gateway_by_ip_with_the_certificate_name_given() {
    // The gateway's certificate names "localhost", not "127.0.0.1": as in the
    // cloud, where hives dial the server's IP and the certificate says "cc-gateway".
    let world = World::running(27_100, 15_000).await;

    let hive = world.start(by_ip(&world, Some("localhost")));

    wait_for(&hive, "connection", |hive| {
        hive.connection == Connection::Connected
    })
    .await;
}

#[tokio::test]
async fn hive_refuses_a_gateway_whose_certificate_does_not_match() {
    let world = World::running(27_110, 15_000).await;

    // No name given: the certificate (for "localhost") does not match the IP.
    let hive = world.start(by_ip(&world, None));

    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(hive.snapshot().connection, Connection::Connecting);
    assert_eq!(world.cc_requests("/api/v1/hive/connect").await, 0);
}
