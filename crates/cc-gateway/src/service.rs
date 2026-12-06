//! The HiveLink gRPC service.

use std::{
    sync::{Arc, atomic::Ordering},
    time::Duration,
};

use hive_common::{observability::LATENCY_BUCKETS_S, shutdown::CancellationToken};
use hive_protocol::{
    cc::{ConnectRequest, ConnectResponse},
    client::{CcClient, CcError},
    convert,
    hivelink::{
        Connect, GatewayMessage, HiveMessage, PingReply, PingRequest, Telemetry,
        TelemetryAck, gateway_message, hive_link_server::HiveLink, hive_message,
    },
};
use opentelemetry::{KeyValue, global, metrics::Histogram};
use tokio::{net::TcpListener, sync::mpsc, time::Instant};
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status, Streaming};
use tracing::{Instrument as _, debug, info, info_span, warn};

use crate::{
    commands,
    config::CallbackConfig,
    identity,
    registry::{Link, Registry},
};

/// Messages buffered per hive before the sender waits.
const OUTBOUND_BUFFER: usize = 32;
/// Unanswered pings after which the gateway drops a hive (CC-9).
const MAX_MISSED_PINGS: u32 = 10;

#[derive(Debug, Clone)]
pub struct HiveLinkService {
    cc: CcClient,
    registry: Arc<Registry>,
    callback: CallbackConfig,
    /// CC-11: how long a command from CC takes to reach the hive and back.
    command_duration: Histogram<f64>,
    /// How long the gateway's own calls to CC take.
    cc_duration: Histogram<f64>,
    /// The server's shutdown; every session's token is a child of it.
    shutdown: CancellationToken,
}

impl HiveLinkService {
    pub fn new(
        cc: CcClient, registry: Arc<Registry>, callback: CallbackConfig,
        shutdown: CancellationToken,
    ) -> Self {
        let meter = global::meter("cc-gateway");
        let command_duration = meter
            .f64_histogram("gateway.command.duration")
            .with_unit("s")
            .with_description("Time from a CC command to the hive's reply")
            .with_boundaries(LATENCY_BUCKETS_S.to_vec())
            .build();
        let cc_duration = meter
            .f64_histogram("gateway.cc.request.duration")
            .with_unit("s")
            .with_description("Calls of the gateway to Communication Control")
            .with_boundaries(LATENCY_BUCKETS_S.to_vec())
            .build();
        Self {
            cc,
            registry,
            callback,
            command_duration,
            cc_duration,
            shutdown,
        }
    }

    /// Runs a call to CC and records how long it took and how it ended.
    async fn timed<T>(
        &self, operation: &'static str, call: impl Future<Output = Result<T, CcError>>,
    ) -> Result<T, CcError> {
        let started = Instant::now();
        let result = call.await;
        let outcome = match &result {
            Ok(_) => "ok",
            Err(CcError::NotFound) => "not_found",
            Err(_) => "error",
        };
        self.cc_duration.record(
            started.elapsed().as_secs_f64(),
            &[
                KeyValue::new("operation", operation),
                KeyValue::new("outcome", outcome),
            ],
        );
        result
    }

    /// Opens a fresh callback port and registers the hive at CC under it.
    /// The port listens before CC learns about it: CC may send a command
    /// right after the connection.
    async fn connect_to_cc(
        &self, connect: &Connect,
    ) -> Result<(u16, TcpListener, ConnectResponse), Status> {
        let port = self
            .registry
            .reserve_port()
            .ok_or_else(|| Status::resource_exhausted("no free callback port"))?;
        let listener = match TcpListener::bind((self.callback.bind, port)).await {
            Ok(listener) => listener,
            Err(error) => {
                self.registry.release_port(port);
                return Err(Status::unavailable(format!(
                    "cannot open callback port {port}: {error}"
                )));
            },
        };
        let request = ConnectRequest {
            hive_schema: self.callback.scheme.clone(),
            hive_ip: self.callback.host.clone(),
            hive_port: port,
            hive_id: connect.hive_id.clone(),
        };
        match self.timed("connect", self.cc.connect(&request)).await {
            Ok(response) if response.connect_result => Ok((port, listener, response)),
            Ok(_) => {
                self.registry.release_port(port);
                Err(Status::unavailable(
                    "Communication Control refused the connection",
                ))
            },
            Err(error) => {
                self.registry.release_port(port);
                Err(to_status(&error))
            },
        }
    }
}

#[tonic::async_trait]
impl HiveLink for HiveLinkService {
    type SessionStream = ReceiverStream<Result<GatewayMessage, Status>>;

    async fn session(
        &self, request: Request<Streaming<HiveMessage>>,
    ) -> Result<Response<Self::SessionStream>, Status> {
        let owner = identity::hive_of(&request)?;
        let mut inbound = request.into_inner();

        let Some(hive_message::Kind::Connect(connect)) =
            inbound.message().await?.and_then(|message| message.kind)
        else {
            return Err(Status::invalid_argument(
                "the first message must be Connect",
            ));
        };
        if connect.hive_id != owner {
            return Err(Status::permission_denied(format!(
                "certificate of hive {owner:?} used for hive {:?}",
                connect.hive_id
            )));
        }

        let span = info_span!("session", hive_id = %connect.hive_id);
        let (port, listener, response) = self
            .connect_to_cc(&connect)
            .instrument(span.clone())
            .await?;

        let (outbound, receiver) = mpsc::channel(OUTBOUND_BUFFER);
        let ack = GatewayMessage {
            kind: Some(gateway_message::Kind::ConnectAck(convert::connect_ack(
                &response,
            ))),
        };
        // The receiver is still here, so the buffer has room: this cannot fail.
        let _ = outbound.try_send(Ok(ack));
        let link = Arc::new(Link::new(outbound, self.shutdown.child_token()));
        let session_id =
            self.registry
                .register(&connect.hive_id, port, Arc::clone(&link));
        span.in_scope(|| {
            info!(port, version = %connect.version, sessions = self.registry.len(), "hive connected");
        });

        // 1. Commands from CC on the callback port.
        tokio::spawn(
            commands::serve(
                listener,
                Arc::clone(&link),
                self.callback.reply_timeout,
                self.command_duration.clone(),
            )
            .instrument(span.clone()),
        );
        // 2. Pings to the hive (CC-9), at the interval CC gave.
        let interval =
            Duration::from_millis(u64::from(response.operational_area.ping_interval_ms));
        tokio::spawn(
            ping_hive(Arc::clone(&link), connect.hive_id.clone(), interval)
                .instrument(span.clone()),
        );
        // 3. Messages from the hive; when they stop, the session ends.
        let registry = Arc::clone(&self.registry);
        let hive_id = connect.hive_id;
        tokio::spawn(
            async move {
                read_hive_messages(inbound, &link).await;
                link.closed.cancel();
                if registry.remove(&hive_id, session_id) {
                    info!(sessions = registry.len(), "hive disconnected");
                }
            }
            .instrument(span),
        );

        Ok(Response::new(ReceiverStream::new(receiver)))
    }

    async fn send_telemetry(
        &self, request: Request<Telemetry>,
    ) -> Result<Response<TelemetryAck>, Status> {
        identity::verify(&request, &request.get_ref().hive_id)?;
        let telemetry = convert::telemetry_from(request.into_inner())
            .map_err(|error| Status::invalid_argument(error.to_string()))?;

        let answer = self
            .timed("telemetry", self.cc.telemetry(&telemetry))
            .await
            .map_err(|error| {
                warn!(hive_id = %telemetry.hive_id, %error, "telemetry not delivered");
                to_status(&error)
            })?;
        debug!(hive_id = %telemetry.hive_id, "telemetry forwarded");
        Ok(Response::new(TelemetryAck {
            timestamp: Some(convert::timestamp(answer.timestamp)),
        }))
    }

    async fn ping(
        &self, request: Request<PingRequest>,
    ) -> Result<Response<PingReply>, Status> {
        identity::verify(&request, &request.get_ref().hive_id)?;
        self.timed("probe", self.cc.probe())
            .await
            .map_err(|error: CcError| {
                debug!(%error, "Communication Control does not answer");
                to_status(&error)
            })?;
        Ok(Response::new(PingReply {
            status: "OK".to_owned(),
            timestamp: Some(convert::timestamp(jiff::Timestamp::now())),
        }))
    }
}

/// Reads what the hive sends until it disconnects or the session is closed.
async fn read_hive_messages(mut inbound: Streaming<HiveMessage>, link: &Link) {
    loop {
        let message = tokio::select! {
            () = link.closed.cancelled() => break,
            message = inbound.message() => message,
        };
        match message {
            Ok(Some(HiveMessage { kind: Some(kind) })) => match kind {
                hive_message::Kind::CommandReply(reply) => {
                    let id = reply.correlation_id.clone();
                    if !link.pending.complete(reply) {
                        debug!(correlation_id = %id, "late reply ignored");
                    }
                },
                hive_message::Kind::PingReply(_) => {
                    link.missed_pings.store(0, Ordering::Relaxed);
                },
                hive_message::Kind::Connect(_) => warn!("repeated Connect ignored"),
            },
            Ok(Some(HiveMessage { kind: None })) => debug!("empty message ignored"),
            Ok(None) => break,
            Err(status) => {
                debug!(%status, "stream from hive broken");
                break;
            },
        }
    }
}

/// Pings the hive every `interval`; after [`MAX_MISSED_PINGS`] pings without
/// a reply the session is closed (CC-9).
async fn ping_hive(link: Arc<Link>, hive_id: String, interval: Duration) {
    if interval.is_zero() {
        return;
    }
    let mut ticker = tokio::time::interval(interval);
    ticker.tick().await; // The first tick is immediate; the hive just connected.
    loop {
        tokio::select! {
            () = link.closed.cancelled() => return,
            _ = ticker.tick() => {},
        }
        let missed = link.missed_pings.fetch_add(1, Ordering::Relaxed);
        if missed >= MAX_MISSED_PINGS {
            warn!(missed, "hive does not answer pings, closing its session");
            let _ = link
                .outbound
                .try_send(Err(Status::unavailable("no answer to 10 pings")));
            link.closed.cancel();
            return;
        }
        let ping = GatewayMessage {
            kind: Some(gateway_message::Kind::Ping(PingRequest {
                hive_id: hive_id.clone(),
                timestamp: Some(convert::timestamp(jiff::Timestamp::now())),
            })),
        };
        if link.outbound.send(Ok(ping)).await.is_err() {
            return;
        }
    }
}

/// What went wrong at CC, in the gRPC terms the hive reacts to.
fn to_status(error: &CcError) -> Status {
    let message = error.to_string();
    match error {
        CcError::Unavailable(_) | CcError::BadResponse(_) => Status::unavailable(message),
        CcError::NotFound => Status::not_found(message),
        CcError::Rejected(_) => Status::failed_precondition(message),
    }
}
