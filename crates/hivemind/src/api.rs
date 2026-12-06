//! The hive's own HTTP API.
//!
//! - `GET /api/v1/ping`: HM-8 (`{"Status": "OK", "Timestamp", "HiveID"}`);
//! - `GET /api/v1/state`: everything the hive knows, for people and tests;
//! - `POST /api/v1/telemetry`: HM-7, send the telemetry to CC now and return it;
//! - `POST /api/v1/command`: HM-4, only in the direct HTTP mode, where CC
//!   calls the hive itself (through the gateway, commands come over gRPC).

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
};
use hive_common::shutdown::CancellationToken;
use hive_protocol::cc::{Command, PingResponse};
use tokio::net::TcpListener;
use tracing::{Instrument as _, Span, warn};

use crate::{
    commands,
    state::{Connection, Hive, SharedHive},
    telemetry::{Trigger, TriggerError},
};

/// How long `POST /api/v1/telemetry` waits for CC's answer.
const TELEMETRY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

#[derive(Debug, Clone)]
struct Api {
    hive: SharedHive,
    trigger: Trigger,
    /// The hive's span: axum runs handlers in tasks of its own.
    span: Span,
}

pub async fn serve(
    listener: TcpListener, hive: SharedHive, trigger: Trigger, accept_commands: bool,
    shutdown: CancellationToken,
) -> std::io::Result<()> {
    let mut router = Router::new()
        .route("/api/v1/ping", get(ping))
        .route("/api/v1/state", get(state))
        .route("/api/v1/telemetry", post(telemetry));
    if accept_commands {
        router = router.route("/api/v1/command", post(command));
    }
    let api = Api {
        hive,
        trigger,
        span: Span::current(),
    };
    axum::serve(listener, router.with_state(api))
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await
}

async fn ping(State(api): State<Api>) -> Json<PingResponse> {
    Json(PingResponse {
        status: "OK".to_owned(),
        timestamp: jiff::Timestamp::now(),
        hive_id: api.hive.update(|hive| hive.id.clone()),
    })
}

/// HM-7 on demand: 200 with the telemetry CC accepted, 503 while the hive is
/// not connected, 502 if CC refused it, 504 if it took too long.
async fn telemetry(State(api): State<Api>) -> Response {
    let span = api.span.clone();
    async move {
        if api.hive.update(|hive| hive.connection) != Connection::Connected {
            return (StatusCode::SERVICE_UNAVAILABLE, "not connected").into_response();
        }
        match api.trigger.request(TELEMETRY_TIMEOUT).await {
            Ok(telemetry) => Json(telemetry).into_response(),
            Err(TriggerError::Timeout) => StatusCode::GATEWAY_TIMEOUT.into_response(),
            Err(error) => (StatusCode::BAD_GATEWAY, error.to_string()).into_response(),
        }
    }
    .instrument(span)
    .await
}

async fn state(State(api): State<Api>) -> Json<Hive> {
    Json(api.hive.snapshot())
}

/// Accepts the real CC format and the PDF one (see `hive_protocol::cc::Command`);
/// answers 200 with the telemetry, 400 for a malformed body, 422 if the
/// command cannot be executed.
async fn command(State(api): State<Api>, body: Bytes) -> Response {
    let span = api.span.clone();
    async move {
        let command: Command = match serde_json::from_slice(&body) {
            Ok(command) => command,
            Err(error) => {
                warn!(%error, "malformed command");
                return (StatusCode::BAD_REQUEST, error.to_string()).into_response();
            },
        };
        match commands::handle(&command, &api.hive, &api.trigger) {
            Ok(telemetry) => Json(telemetry).into_response(),
            Err(error) => {
                (StatusCode::UNPROCESSABLE_ENTITY, error.to_string()).into_response()
            },
        }
    }
    .instrument(span)
    .await
}
