//! Through cc-gateway: HiveLink gRPC over mutual TLS.

use std::{fs, time::Duration};

use anyhow::Context as _;
use hive_protocol::{
    cc::{Interference, OperationalArea},
    convert,
    hivelink::{
        CommandReply, Connect, GatewayMessage, HiveMessage, PingReply, PingRequest,
        gateway_message, hive_link_client::HiveLinkClient, hive_message,
    },
};
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;
use tonic::{
    Status, Streaming,
    transport::{Certificate, Channel, ClientTlsConfig, Endpoint, Identity},
};

use crate::config::{GatewayConfig, TlsConfig};

/// Messages buffered towards the gateway before the sender waits.
const OUTBOUND_BUFFER: usize = 32;
/// TCP + TLS connect timeout.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, thiserror::Error)]
pub enum GrpcError {
    #[error("cannot reach the gateway: {0}")]
    Transport(#[from] tonic::transport::Error),
    #[error("gateway refused: {0}")]
    Refused(#[from] Status),
    #[error("gateway closed the session before ConnectAck")]
    NoAck,
    #[error("invalid ConnectAck: {0}")]
    BadAck(#[from] convert::ConvertError),
}

/// Where and how to reach the gateway; built once at start.
#[derive(Debug, Clone)]
pub struct Gateway {
    endpoint: Endpoint,
}

impl Gateway {
    /// Reads the certificates; fails at start rather than on every retry.
    pub fn new(config: &GatewayConfig) -> anyhow::Result<Self> {
        let endpoint = Endpoint::from_shared(config.url.to_string())?
            .connect_timeout(CONNECT_TIMEOUT)
            .tls_config(client_tls(&config.tls)?)?;
        Ok(Self { endpoint })
    }

    /// Opens a session: `Connect` → `ConnectAck` (HM-1, HM-2).
    pub async fn connect(&self, hive_id: &str) -> Result<Session, GrpcError> {
        let channel = self.endpoint.connect().await?;
        let mut client = HiveLinkClient::new(channel);

        let (outbound, receiver) = mpsc::channel(OUTBOUND_BUFFER);
        let connect = HiveMessage {
            kind: Some(hive_message::Kind::Connect(Connect {
                hive_id: hive_id.to_owned(),
                version: env!("CARGO_PKG_VERSION").to_owned(),
            })),
        };
        // The receiver is right here, so the buffer has room.
        let _ = outbound.try_send(connect);
        let mut inbound = client
            .session(ReceiverStream::new(receiver))
            .await?
            .into_inner();

        let Some(GatewayMessage {
            kind: Some(gateway_message::Kind::ConnectAck(ack)),
        }) = inbound.message().await?
        else {
            return Err(GrpcError::NoAck);
        };
        let (area, zones) = convert::connect_ack_from(&ack)?;
        Ok(Session {
            inbound,
            responder: Responder { outbound },
            caller: Caller {
                client,
                hive_id: hive_id.to_owned(),
            },
            area,
            zones,
        })
    }
}

/// An open session with the gateway, split into the parts its tasks own.
#[derive(Debug)]
pub struct Session {
    /// From the gateway: commands and pings.
    pub inbound: Streaming<GatewayMessage>,
    /// To the gateway, over the same stream.
    pub responder: Responder,
    /// Unary calls (ping, telemetry).
    pub caller: Caller,
    /// The initial state from CC (HM-2).
    pub area: OperationalArea,
    pub zones: Vec<Interference>,
}

/// Answers on the session stream.
#[derive(Debug, Clone)]
pub struct Responder {
    outbound: mpsc::Sender<HiveMessage>,
}

impl Responder {
    /// Answers a gateway's ping (HM-8).
    pub async fn pong(&self) -> bool {
        let reply = PingReply {
            status: "OK".to_owned(),
            timestamp: Some(convert::timestamp(jiff::Timestamp::now())),
        };
        self.send(hive_message::Kind::PingReply(reply)).await
    }

    /// Answers a command (request-reply: same correlation ID).
    pub async fn reply(&self, reply: CommandReply) -> bool {
        self.send(hive_message::Kind::CommandReply(reply)).await
    }

    async fn send(&self, kind: hive_message::Kind) -> bool {
        self.outbound
            .send(HiveMessage { kind: Some(kind) })
            .await
            .is_ok()
    }
}

/// Unary calls to the gateway; cheap to clone (the channel is shared).
#[derive(Debug, Clone)]
pub struct Caller {
    client: HiveLinkClient<Channel>,
    hive_id: String,
}

impl Caller {
    /// Is Communication Control alive (HM-9)?
    pub async fn ping(&mut self) -> Result<(), Status> {
        let request = PingRequest {
            hive_id: self.hive_id.clone(),
            timestamp: Some(convert::timestamp(jiff::Timestamp::now())),
        };
        self.client.ping(request).await.map(drop)
    }

    /// Telemetry, forwarded by the gateway to CC (HM-3).
    pub async fn send_telemetry(
        &mut self, telemetry: hive_protocol::hivelink::Telemetry,
    ) -> Result<(), Status> {
        self.client.send_telemetry(telemetry).await.map(drop)
    }
}

fn client_tls(config: &TlsConfig) -> anyhow::Result<ClientTlsConfig> {
    let tls = ClientTlsConfig::new()
        .ca_certificate(Certificate::from_pem(pem(&config.ca)?))
        .identity(Identity::from_pem(pem(&config.cert)?, pem(&config.key)?));
    // Verify the certificate against this name instead of the URL's host.
    Ok(match &config.domain {
        Some(domain) => tls.domain_name(domain),
        None => tls,
    })
}

/// The PEM itself, or the content of the file it names.
fn pem(value: &str) -> anyhow::Result<Vec<u8>> {
    if value.trim_start().starts_with("-----BEGIN") {
        Ok(value.as_bytes().to_vec())
    } else {
        fs::read(value).with_context(|| format!("cannot read {value}"))
    }
}

#[cfg(test)]
mod tests {
    use super::pem;

    #[test]
    fn pem_is_taken_inline_or_from_a_file() {
        let text = "-----BEGIN CERTIFICATE-----\nMIIB\n-----END CERTIFICATE-----\n";
        let dir =
            std::env::temp_dir().join(format!("hivemind-pem-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("ca.pem");
        std::fs::write(&file, text).unwrap();

        assert_eq!(pem(text).unwrap(), text.as_bytes());
        assert_eq!(pem(file.to_str().unwrap()).unwrap(), text.as_bytes());
        assert!(pem("/no/such/file.pem").is_err());

        std::fs::remove_dir_all(dir).unwrap();
    }
}
