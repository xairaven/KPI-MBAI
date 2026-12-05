//! The hive's own HTTP API.
//!
//! - `GET /api/v1/ping`: HM-8 (`{"Status": "OK", "Timestamp", "HiveID"}`);
//! - `GET /api/v1/state`: everything the hive knows, for people and tests.

use axum::{Json, Router, extract::State, routing::get};
use hive_common::shutdown::CancellationToken;
use hive_protocol::cc::PingResponse;
use tokio::net::TcpListener;

use crate::state::{Hive, SharedHive};

pub async fn serve(
    listener: TcpListener, hive: SharedHive, shutdown: CancellationToken,
) -> std::io::Result<()> {
    let router = Router::new()
        .route("/api/v1/ping", get(ping))
        .route("/api/v1/state", get(state))
        .with_state(hive);
    axum::serve(listener, router)
        .with_graceful_shutdown(shutdown.cancelled_owned())
        .await
}

async fn ping(State(hive): State<SharedHive>) -> Json<PingResponse> {
    Json(PingResponse {
        status: "OK".to_owned(),
        timestamp: jiff::Timestamp::now(),
        hive_id: hive.update(|hive| hive.id.clone()),
    })
}

async fn state(State(hive): State<SharedHive>) -> Json<Hive> {
    Json(hive.snapshot())
}
