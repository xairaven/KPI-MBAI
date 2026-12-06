//! The connection lifecycle: connect with retries (HM-1), serve the session,
//! and when it ends (link lost, CC silent for 10 pings), connect again (HM-9).

use std::{fmt, time::Duration};

use backon::{ExponentialBuilder, Retryable as _};
use hive_common::shutdown::CancellationToken;
use hive_protocol::{
    convert,
    hivelink::{self, CommandReply, GatewayMessage, command_reply, gateway_message},
};
use tonic::Streaming;
use tracing::{debug, error, info, warn};

use crate::{
    commands,
    config::Config,
    link::{Caller, Connected, Link, LinkError, grpc::Responder},
    state::{Connection, SharedHive},
    telemetry::{self, Requests, Trigger},
};

/// Pings to CC that may fail in a row before the hive gives up the session.
const MAX_FAILED_PINGS: u32 = 10;
/// Shortest ping and telemetry interval: `interval(0)` would panic, and a
/// hive flooding CC helps nobody.
const MIN_INTERVAL: Duration = Duration::from_millis(100);

/// Why a session ended.
#[derive(Debug)]
enum End {
    /// The gateway closed the stream or the connection broke.
    LinkLost(String),
    /// CC did not answer [`MAX_FAILED_PINGS`] pings in a row (HM-9).
    CcSilent,
    /// CC answered telemetry with 404: it does not know the hive (restarted).
    Forgotten,
}

impl fmt::Display for End {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LinkLost(reason) => write!(f, "link lost: {reason}"),
            Self::CcSilent => write!(f, "{MAX_FAILED_PINGS} pings without an answer"),
            Self::Forgotten => write!(f, "Communication Control does not know the hive"),
        }
    }
}

/// Keeps the hive connected until `shutdown`.
pub async fn run(
    config: &Config, link: Link, hive: SharedHive, trigger: Trigger,
    mut requests: Requests, shutdown: CancellationToken,
) {
    loop {
        let session = tokio::select! {
            () = shutdown.cancelled() => return,
            session = connect(config, &link, &hive) => session,
        };
        let end = tokio::select! {
            () = shutdown.cancelled() => return,
            end = serve(session, config, &hive, &trigger, &mut requests) => end,
        };
        warn!(reason = %end, "session ended, reconnecting");
        // A link failure is an Error (HM-9); a CC that merely forgot the hive
        // is a plain reconnect (see the hive state diagram).
        let next = match end {
            End::Forgotten => Connection::Connecting,
            End::LinkLost(_) | End::CcSilent => Connection::Error,
        };
        hive.update(|hive| hive.connection = next);
    }
}

/// HM-1: try again and again, waiting longer each time (exponential backoff
/// with jitter, between `retry.min_delay` and `retry.max_delay`).
async fn connect(config: &Config, link: &Link, hive: &SharedHive) -> Connected {
    let hive_id = hive.update(|hive| hive.id.clone());
    let backoff = ExponentialBuilder::default()
        .with_min_delay(config.retry.min_delay)
        .with_max_delay(config.retry.max_delay)
        .with_jitter()
        .without_max_times();

    let mut attempt = 0_u32;
    loop {
        let result = (|| {
            attempt += 1;
            link.connect(&hive_id)
        })
        .retry(backoff)
        .notify(|error: &LinkError, delay: Duration| {
            if error.is_misconfiguration() {
                error!(%error, ?delay, "connection refused, check the configuration");
            } else {
                warn!(%error, ?delay, "cannot connect, retrying");
            }
        })
        .await;
        match result {
            Ok(session) => {
                info!(attempts = attempt, "connected");
                return session;
            },
            // Unreachable with `without_max_times`, but never give up anyway.
            Err(error) => warn!(%error, "retries exhausted, starting over"),
        }
    }
}

/// Serves one session until it ends.
async fn serve(
    connected: Connected, config: &Config, hive: &SharedHive, trigger: &Trigger,
    requests: &mut Requests,
) -> End {
    let Connected {
        area,
        zones,
        caller,
        stream,
    } = connected;
    let ping_interval = interval(config.overrides.ping_interval, area.ping_interval_ms);
    let telemetry_interval = interval(
        config.overrides.telemetry_interval,
        area.telemetry_interval_ms,
    );
    if let Err(error) =
        hive.update(|hive| hive.connected(area, zones, config.overrides.speed))
    {
        warn!(%error, "the EW zones close the way, the hive stopped");
    }
    info!(?ping_interval, ?telemetry_interval, "initial state stored");

    let pings = ping_cc(caller.clone(), ping_interval, hive);
    let telemetry = telemetry::run(caller, telemetry_interval, hive, requests);
    if let Some((inbound, responder)) = stream {
        tokio::select! {
            end = read_gateway(inbound, &responder, hive, trigger) => end,
            end = pings => end,
            telemetry::Forgotten = telemetry => End::Forgotten,
        }
    } else {
        // HTTP mode: commands arrive at the API.
        tokio::select! {
            end = pings => end,
            telemetry::Forgotten = telemetry => End::Forgotten,
        }
    }
}

/// The configured override, or the interval CC gave, never below [`MIN_INTERVAL`].
fn interval(configured: Option<Duration>, from_cc_ms: u32) -> Duration {
    configured
        .unwrap_or_else(|| Duration::from_millis(u64::from(from_cc_ms)))
        .max(MIN_INTERVAL)
}

/// Commands and pings from the gateway.
async fn read_gateway(
    mut inbound: Streaming<GatewayMessage>, responder: &Responder, hive: &SharedHive,
    trigger: &Trigger,
) -> End {
    loop {
        let message = match inbound.message().await {
            Ok(Some(message)) => message,
            Ok(None) => return End::LinkLost("gateway closed the session".to_owned()),
            Err(status) => return End::LinkLost(status.message().to_owned()),
        };
        let delivered = match message.kind {
            Some(gateway_message::Kind::Ping(_)) => responder.pong().await,
            Some(gateway_message::Kind::Command(command)) => {
                responder
                    .reply(handle_command(command, hive, trigger))
                    .await
            },
            Some(gateway_message::Kind::ConnectAck(_)) | None => true,
        };
        if !delivered {
            return End::LinkLost("cannot write to the gateway".to_owned());
        }
    }
}

/// A command from the stream, answered over the stream (request-reply).
fn handle_command(
    command: hivelink::Command, hive: &SharedHive, trigger: &Trigger,
) -> CommandReply {
    let correlation_id = command.correlation_id.clone();
    let result = match convert::command_from(command) {
        Ok(command) => match commands::handle(&command, hive, trigger) {
            Ok(telemetry) => command_reply::Result::Telemetry(convert::telemetry(
                &telemetry,
                jiff::Timestamp::now(),
            )),
            Err(error) => command_reply::Result::Error(error.to_string()),
        },
        Err(error) => {
            warn!(%error, "invalid command");
            command_reply::Result::Error(error.to_string())
        },
    };
    CommandReply {
        correlation_id,
        result: Some(result),
    }
}

/// HM-9: ping CC every `interval`; [`MAX_FAILED_PINGS`] failures in a row end
/// the session.
async fn ping_cc(mut caller: Caller, interval: Duration, hive: &SharedHive) -> End {
    let mut ticker = tokio::time::interval(interval);
    loop {
        ticker.tick().await;
        // A ping must not outlive the next one.
        let result = tokio::time::timeout(interval, caller.ping()).await;
        let failed = match result {
            Ok(Ok(())) => {
                hive.update(|hive| hive.failed_pings = 0);
                continue;
            },
            Ok(Err(error)) => {
                debug!(%error, "ping failed");
                hive.update(|hive| {
                    hive.failed_pings += 1;
                    hive.failed_pings
                })
            },
            Err(_) => {
                debug!("ping timed out");
                hive.update(|hive| {
                    hive.failed_pings += 1;
                    hive.failed_pings
                })
            },
        };
        warn!(failed, "Communication Control does not answer");
        if failed >= MAX_FAILED_PINGS {
            return End::CcSilent;
        }
    }
}
