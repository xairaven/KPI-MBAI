//! The HTTP side of a session: Communication Control sends commands to
//! `POST /api/v1/command` on the hive's callback port; the gateway forwards
//! them into the hive's stream and answers with the hive's reply.
//!
//! | Answer | When |
//! |---|---|
//! | 200 + telemetry (CC JSON) | the hive executed the command |
//! | 400 | the body is not a command |
//! | 422 | the hive refused the command |
//! | 502 | the hive answered something unreadable |
//! | 503 | the hive's session is closing |
//! | 504 | no answer within `reply_timeout` |

use std::{sync::Arc, time::Duration};

use axum::{
    Json, Router,
    body::Bytes,
    extract::State,
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use hive_protocol::{
    cc,
    hivelink::{CommandReply, GatewayMessage, command_reply, gateway_message},
};
use opentelemetry::{KeyValue, metrics::Histogram};
use tokio::{net::TcpListener, time::Instant};
use tracing::{Instrument as _, Span, debug, info, warn};

use hive_protocol::convert;

use crate::registry::Link;

/// Path CC calls: its `HiveMindPath` setting (`api/v1`) + `/command`.
pub const COMMAND_PATH: &str = "/api/v1/command";

#[derive(Debug)]
struct Handler {
    link: Arc<Link>,
    reply_timeout: Duration,
    duration: Histogram<f64>,
    /// The session's span: axum runs handlers in tasks of its own, which do
    /// not inherit it, so each request enters it explicitly.
    span: Span,
}

/// Serves the hive's callback port until its session closes.
pub async fn serve(
    listener: TcpListener, link: Arc<Link>, reply_timeout: Duration,
    duration: Histogram<f64>,
) {
    let closed = link.closed.clone();
    let handler = Arc::new(Handler {
        link,
        reply_timeout,
        duration,
        span: Span::current(),
    });
    let router = Router::new()
        .route(COMMAND_PATH, post(command))
        .with_state(handler);
    let server =
        axum::serve(listener, router).with_graceful_shutdown(closed.cancelled_owned());
    if let Err(error) = server.await {
        warn!(%error, "callback port failed");
    }
}

async fn command(State(handler): State<Arc<Handler>>, body: Bytes) -> Response {
    let span = handler.span.clone();
    handle(handler, body).instrument(span).await
}

async fn handle(handler: Arc<Handler>, body: Bytes) -> Response {
    let command: cc::Command = match serde_json::from_slice(&body) {
        Ok(command) => command,
        Err(error) => {
            warn!(%error, "malformed command from Communication Control");
            return (StatusCode::BAD_REQUEST, error.to_string()).into_response();
        },
    };
    let name = convert::command_name(&command.kind);
    let started = Instant::now();

    let (status, response) = handler.forward(command).await;

    let elapsed = started.elapsed();
    handler.duration.record(
        elapsed.as_secs_f64(),
        &[
            KeyValue::new("command", name),
            KeyValue::new("status", i64::from(status.as_u16())),
        ],
    );
    info!(
        command = name,
        status = status.as_u16(),
        elapsed_ms = elapsed.as_millis(),
        "command"
    );
    response
}

impl Handler {
    /// Request-reply: push the command with a fresh correlation ID, wait for
    /// the `CommandReply` with the same ID.
    async fn forward(&self, command: cc::Command) -> (StatusCode, Response) {
        let (id, reply) = self.link.pending.register();
        let message = GatewayMessage {
            kind: Some(gateway_message::Kind::Command(convert::command(
                command,
                id.clone(),
            ))),
        };
        if self.link.outbound.send(Ok(message)).await.is_err() {
            self.link.pending.forget(&id);
            return answer(StatusCode::SERVICE_UNAVAILABLE, "hive session is closed");
        }

        match tokio::time::timeout(self.reply_timeout, reply).await {
            Ok(Ok(reply)) => from_reply(reply),
            // The slot was dropped: the session ended while waiting.
            Ok(Err(_)) => answer(StatusCode::SERVICE_UNAVAILABLE, "hive disconnected"),
            Err(_) => {
                self.link.pending.forget(&id);
                answer(StatusCode::GATEWAY_TIMEOUT, "hive did not answer in time")
            },
        }
    }
}

fn from_reply(reply: CommandReply) -> (StatusCode, Response) {
    match reply.result {
        Some(command_reply::Result::Telemetry(telemetry)) => {
            match convert::telemetry_from(telemetry) {
                Ok(telemetry) => (StatusCode::OK, Json(telemetry).into_response()),
                Err(error) => {
                    debug!(%error, "unreadable telemetry in reply");
                    answer(StatusCode::BAD_GATEWAY, "hive sent invalid telemetry")
                },
            }
        },
        Some(command_reply::Result::Error(error)) => answer(
            StatusCode::UNPROCESSABLE_ENTITY,
            &format!("hive refused: {error}"),
        ),
        None => answer(StatusCode::BAD_GATEWAY, "empty reply from hive"),
    }
}

fn answer(status: StatusCode, message: &str) -> (StatusCode, Response) {
    (status, (status, message.to_owned()).into_response())
}
