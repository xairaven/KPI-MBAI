//! The direct HTTP mode: the real hive against a wiremock Communication
//! Control, which the hive calls and which calls the hive's API back.

#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::indexing_slicing,
    reason = "test helpers: a failed setup should fail the test"
)]

use std::time::Duration;

use hive_common::shutdown::CancellationToken;
use hive_protocol::cc::HiveState;
use hivemind::{
    config::{
        ApiConfig, AvoidanceConfig, CcConfig, Config, Coordinates, HiveConfig,
        LinkConfig, MovementConfig, Overrides, RetryConfig,
    },
    state::{Connection, Hive, SharedHive},
};
use serde_json::{Value, json};
use wiremock::{
    Mock, MockServer, ResponseTemplate,
    matchers::{method, path},
};

const START: Coordinates = Coordinates {
    latitude: 48.68,
    longitude: 38.04,
};

struct World {
    cc: MockServer,
    /// The port the hive tells CC, if not its own (behind an ingress).
    callback_port: Option<u16>,
    shutdown: CancellationToken,
}

impl Drop for World {
    fn drop(&mut self) {
        self.shutdown.cancel();
    }
}

impl World {
    async fn new() -> Self {
        Self {
            cc: MockServer::start().await,
            callback_port: None,
            shutdown: CancellationToken::new(),
        }
    }

    /// CC accepts connections (only the first `times` ones if given).
    async fn cc_accepts(&self, ping_interval_ms: u32, times: Option<u64>) {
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
        let mock = Mock::given(method("POST"))
            .and(path("/api/v1/hive/connect"))
            .respond_with(ResponseTemplate::new(200).set_body_json(body));
        match times {
            Some(times) => mock.up_to_n_times(times).mount(&self.cc).await,
            None => mock.mount(&self.cc).await,
        }
    }

    async fn cc_takes_telemetry(&self) {
        Mock::given(method("POST"))
            .and(path("/api/v1/hive/telemetry"))
            .respond_with(
                ResponseTemplate::new(200)
                    .set_body_json(json!({"Timestamp": "2026-12-06T10:00:00Z"})),
            )
            .mount(&self.cc)
            .await;
    }

    async fn cc_pings(&self, status: u16) {
        Mock::given(method("GET"))
            .and(path("/api/v1/client/area"))
            .respond_with(ResponseTemplate::new(status))
            .mount(&self.cc)
            .await;
    }

    fn start_hive(&self) -> SharedHive {
        let config = Config {
            hive: HiveConfig {
                id: "1".into(),
                initial_location: Some(START),
            },
            link: LinkConfig::Http {
                cc: CcConfig {
                    url: self.cc.uri().parse().unwrap(),
                    callback_scheme: "http".into(),
                    callback_host: "hive-1".into(),
                    callback_port: self.callback_port,
                    request_timeout: Duration::from_secs(2),
                },
            },
            // Any free port: the hive tells CC the one it got.
            api: ApiConfig {
                listen: "127.0.0.1:0".parse().unwrap(),
            },
            retry: RetryConfig {
                min_delay: Duration::from_millis(50),
                max_delay: Duration::from_millis(200),
            },
            movement: MovementConfig {
                tick: Duration::from_millis(50),
            },
            avoidance: AvoidanceConfig::default(),
            overrides: Overrides::default(),
        };
        let hive = SharedHive::new(Hive::new("1".into(), Some(START.into())));
        tokio::spawn(hivemind::run_with(
            config,
            hive.clone(),
            self.shutdown.clone(),
        ));
        hive
    }

    /// What the hive sent to `POST /api/v1/hive/connect`.
    async fn connect_requests(&self) -> Vec<Value> {
        let requests = self.cc.received_requests().await.unwrap();
        requests
            .iter()
            .filter(|request| request.url.path() == "/api/v1/hive/connect")
            .map(|request| request.body_json().unwrap())
            .collect()
    }

    /// The port the hive's API listens on, as it told CC.
    async fn hive_port(&self) -> u64 {
        self.connect_requests().await[0]["HivePort"]
            .as_u64()
            .unwrap()
    }
}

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

async fn connected_hive(world: &World) -> SharedHive {
    world.cc_accepts(15_000, None).await;
    world.cc_pings(200).await;
    world.cc_takes_telemetry().await;
    let hive = world.start_hive();
    wait_for(&hive, "connection", |hive| {
        hive.connection == Connection::Connected
    })
    .await;
    hive
}

#[tokio::test]
async fn hive_registers_with_its_own_address() {
    let world = World::new().await;
    connected_hive(&world).await;

    let requests = world.connect_requests().await;
    let port = requests[0]["HivePort"].as_u64().unwrap();
    assert_ne!(port, 0);
    assert_eq!(
        requests,
        vec![
            json!({"HiveSchema": "http", "HiveIP": "hive-1", "HivePort": port, "HiveID": "1"})
        ]
    );
}

#[tokio::test]
async fn cc_commands_in_both_formats_are_answered_with_telemetry() {
    let world = World::new().await;
    connected_hive(&world).await;
    let url = format!(
        "http://127.0.0.1:{}/api/v1/command",
        world.hive_port().await
    );
    let client = reqwest::Client::new();

    // The real CC format…
    let real = client
        .post(&url)
        .json(&json!({"commandType": "Move", "Destination": {"Latitude": 48.7, "Longitude": 38.0},
                      "CommandType": 2, "Timestamp": "2026-12-05T12:00:00+02:00"}))
        .send()
        .await
        .unwrap();
    // …and the PDF one.
    let pdf = client
        .post(&url)
        .json(
            &json!({"commandType": "GetTelemetry", "commandPayload": null,
                      "timestamp": "2026-12-05T10:00:00Z"}),
        )
        .send()
        .await
        .unwrap();

    // Both are answered with the telemetry after the command: the hive is
    // already flying (Move, 5 km/h). The position is not compared: it
    // changes by centimeters every 50 ms tick.
    for response in [real, pdf] {
        assert_eq!(response.status(), 200);
        let telemetry: Value = response.json().await.unwrap();
        assert_eq!(
            (
                &telemetry["HiveID"],
                &telemetry["State"],
                &telemetry["Speed"]
            ),
            (&json!("1"), &json!(2), &json!(5.0))
        );
    }
}

#[tokio::test]
async fn malformed_command_is_a_bad_request() {
    let world = World::new().await;
    connected_hive(&world).await;
    let url = format!(
        "http://127.0.0.1:{}/api/v1/command",
        world.hive_port().await
    );

    let response = reqwest::Client::new()
        .post(url)
        .json(&json!({"commandType": "Move"}))
        .send()
        .await
        .unwrap();

    assert_eq!(response.status(), 400);
}

#[tokio::test]
async fn ping_endpoint_answers_with_the_hive_id() {
    let world = World::new().await;
    connected_hive(&world).await;

    let url = format!("http://127.0.0.1:{}/api/v1/ping", world.hive_port().await);
    let answer: Value = reqwest::get(url).await.unwrap().json().await.unwrap();

    assert_eq!(
        (answer["Status"].as_str(), answer["HiveID"].as_str()),
        (Some("OK"), Some("1"))
    );
    assert!(answer["Timestamp"].is_string());
}

#[tokio::test]
async fn silent_cc_puts_the_hive_into_error_and_it_reconnects() {
    let world = World::new().await;
    world.cc_accepts(30, Some(1)).await;
    world.cc_pings(500).await;
    world.cc_takes_telemetry().await;
    let hive = world.start_hive();

    wait_for(&hive, "Error", |hive| hive.connection == Connection::Error).await;
    assert_eq!(hive.snapshot().reported_state(), HiveState::Error);

    world.cc_accepts(15_000, None).await;
    wait_for(&hive, "reconnection", |hive| hive.connections == 2).await;
    assert_eq!(hive.snapshot().connection, Connection::Connected);
}

#[tokio::test]
async fn telemetry_goes_directly_to_cc() {
    let world = World::new().await;
    connected_hive(&world).await;

    // The first telemetry is sent right after connecting.
    let sent = tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let requests = world.cc.received_requests().await.unwrap();
            if let Some(request) = requests
                .iter()
                .find(|request| request.url.path() == "/api/v1/hive/telemetry")
            {
                break request.body_json::<Value>().unwrap();
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("no telemetry");

    assert_eq!((&sent["HiveID"], &sent["State"]), (&json!("1"), &json!(1)));
}

#[tokio::test]
async fn behind_an_ingress_the_hive_gives_cc_the_public_port() {
    let mut world = World::new().await;
    world.callback_port = Some(443);
    connected_hive(&world).await;

    assert_eq!(world.connect_requests().await[0]["HivePort"], json!(443));
}
