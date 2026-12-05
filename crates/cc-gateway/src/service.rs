//! The HiveLink gRPC service.

use std::sync::Arc;

use hive_protocol::{
    cc::ConnectRequest,
    hivelink::{
        Connect, GatewayMessage, HiveMessage, PingReply, PingRequest, Telemetry,
        TelemetryAck, gateway_message, hive_link_server::HiveLink, hive_message,
    },
};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{Request, Response, Status, Streaming};
use tracing::{Instrument as _, debug, info, info_span, warn};

use crate::{
    cc::{CcClient, CcError},
    config::CallbackConfig,
    convert, identity,
    registry::Registry,
};

/// Messages buffered per hive before the sender waits.
const OUTBOUND_BUFFER: usize = 32;

#[derive(Debug, Clone)]
pub struct HiveLinkService {
    cc: CcClient,
    registry: Arc<Registry>,
    callback: CallbackConfig,
}

impl HiveLinkService {
    pub const fn new(
        cc: CcClient, registry: Arc<Registry>, callback: CallbackConfig,
    ) -> Self {
        Self {
            cc,
            registry,
            callback,
        }
    }

    /// Registers the hive at CC under a fresh callback port.
    async fn connect_to_cc(
        &self, connect: &Connect,
    ) -> Result<(u16, hive_protocol::cc::ConnectResponse), Status> {
        let port = self
            .registry
            .reserve_port()
            .ok_or_else(|| Status::resource_exhausted("no free callback port"))?;
        let request = ConnectRequest {
            hive_schema: self.callback.scheme.clone(),
            hive_ip: self.callback.host.clone(),
            hive_port: port,
            hive_id: connect.hive_id.clone(),
        };
        match self.cc.connect(&request).await {
            Ok(response) if response.connect_result => Ok((port, response)),
            Ok(_) => {
                self.registry.release_port(port);
                Err(Status::unavailable(
                    "Communication Control refused the connection",
                ))
            },
            Err(error) => {
                self.registry.release_port(port);
                Err(error.into())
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
        let (port, response) = self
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
        let session_id = self.registry.register(&connect.hive_id, port, outbound);
        span.in_scope(|| {
            info!(port, version = %connect.version, sessions = self.registry.len(), "hive connected");
        });

        let registry = Arc::clone(&self.registry);
        let hive_id = connect.hive_id;
        tokio::spawn(
            async move {
                read_hive_messages(inbound).await;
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
        let telemetry = convert::telemetry(request.into_inner())?;

        let answer = self.cc.telemetry(&telemetry).await.inspect_err(|error| {
            warn!(hive_id = %telemetry.hive_id, %error, "telemetry not delivered");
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
        self.cc.probe().await.map_err(|error: CcError| {
            debug!(%error, "Communication Control does not answer");
            Status::from(error)
        })?;
        Ok(Response::new(PingReply {
            status: "OK".to_owned(),
            timestamp: Some(convert::timestamp(jiff::Timestamp::now())),
        }))
    }
}

/// Reads what the hive sends until it disconnects. Command replies and pings
/// are handled in the next steps; for now they are only logged.
async fn read_hive_messages(mut inbound: Streaming<HiveMessage>) {
    loop {
        match inbound.message().await {
            Ok(Some(message)) => debug!(?message, "message from hive"),
            Ok(None) => break,
            Err(status) => {
                debug!(%status, "stream from hive broken");
                break;
            },
        }
    }
}
