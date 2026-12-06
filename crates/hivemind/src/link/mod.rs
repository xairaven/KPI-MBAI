//! How the hive reaches Communication Control: through cc-gateway (gRPC) or
//! directly (HTTP). Everything above this module is the same for both.

pub mod grpc;
pub mod http;

use hive_protocol::{
    cc::{Interference, OperationalArea, Telemetry},
    client::{CcClient, CcError},
    convert,
    hivelink::GatewayMessage,
};
use tokio::time::Instant;
use tonic::{Code, Streaming};

use crate::metrics;

#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    #[error(transparent)]
    Grpc(#[from] grpc::GrpcError),
    #[error(transparent)]
    Http(#[from] http::HttpError),
}

impl LinkError {
    /// Retrying will not help until someone fixes the configuration (wrong
    /// certificate or hive ID, CC rejecting the request).
    pub fn is_misconfiguration(&self) -> bool {
        match self {
            Self::Grpc(grpc::GrpcError::Refused(status)) => {
                matches!(
                    status.code(),
                    Code::PermissionDenied | Code::Unauthenticated
                )
            },
            Self::Http(http::HttpError::Cc(CcError::Rejected(_))) => true,
            _ => false,
        }
    }
}

#[derive(Debug, Clone)]
pub enum Link {
    /// Boxed: the TLS configuration makes it four times the size of `Http`.
    Grpc(Box<grpc::Gateway>),
    Http(http::Direct),
}

/// A link that has just connected.
#[derive(Debug)]
pub struct Connected {
    /// The initial state from CC (HM-2).
    pub area: OperationalArea,
    pub zones: Vec<Interference>,
    /// Calls to CC (ping, telemetry).
    pub caller: Caller,
    /// gRPC only: the session stream with commands and pings. In the HTTP
    /// mode CC calls the hive's API instead.
    pub stream: Option<(Streaming<GatewayMessage>, grpc::Responder)>,
}

impl Link {
    /// Registers the hive at CC.
    pub async fn connect(&self, hive_id: &str) -> Result<Connected, LinkError> {
        let started = Instant::now();
        let result = self.connect_untimed(hive_id).await;
        let outcome = if result.is_ok() { "ok" } else { "error" };
        metrics::cc_request("connect", outcome, started.elapsed());
        result
    }

    async fn connect_untimed(&self, hive_id: &str) -> Result<Connected, LinkError> {
        match self {
            Self::Grpc(gateway) => {
                let session = gateway.connect(hive_id).await?;
                Ok(Connected {
                    area: session.area,
                    zones: session.zones,
                    caller: Caller::Grpc(session.caller),
                    stream: Some((session.inbound, session.responder)),
                })
            },
            Self::Http(direct) => {
                let (area, zones) = direct.connect(hive_id).await?;
                Ok(Connected {
                    area,
                    zones,
                    caller: Caller::Http(direct.client()),
                    stream: None,
                })
            },
        }
    }
}

/// Why telemetry did not reach CC.
#[derive(Debug, thiserror::Error)]
pub enum SendError {
    /// CC does not know the hive (it restarted): connect again.
    #[error("Communication Control does not know the hive")]
    Forgotten,
    #[error("{0}")]
    Failed(String),
}

/// Calls the hive makes to CC.
#[derive(Debug, Clone)]
pub enum Caller {
    Grpc(grpc::Caller),
    Http(CcClient),
}

impl Caller {
    /// Is Communication Control alive (HM-9)? Through the gateway, which
    /// probes CC; directly, with the same probe (CC has no ping endpoint).
    pub async fn ping(&mut self) -> Result<(), String> {
        let started = Instant::now();
        let result = self.ping_untimed().await;
        let outcome = if result.is_ok() { "ok" } else { "error" };
        metrics::cc_request("ping", outcome, started.elapsed());
        result
    }

    async fn ping_untimed(&mut self) -> Result<(), String> {
        match self {
            Self::Grpc(caller) => {
                caller.ping().await.map_err(|status| status.to_string())
            },
            Self::Http(client) => client.probe().await.map_err(|error| error.to_string()),
        }
    }

    /// `POST /api/v1/hive/telemetry`, directly or through the gateway (HM-3).
    pub async fn send_telemetry(
        &mut self, telemetry: &Telemetry,
    ) -> Result<(), SendError> {
        let started = Instant::now();
        let result = self.send_telemetry_untimed(telemetry).await;
        let outcome = match &result {
            Ok(()) => "ok",
            Err(SendError::Forgotten) => "forgotten",
            Err(SendError::Failed(_)) => "error",
        };
        metrics::cc_request("telemetry", outcome, started.elapsed());
        result
    }

    async fn send_telemetry_untimed(
        &mut self, telemetry: &Telemetry,
    ) -> Result<(), SendError> {
        match self {
            Self::Grpc(caller) => {
                let message = convert::telemetry(telemetry, jiff::Timestamp::now());
                caller.send_telemetry(message).await.map_err(|status| {
                    if status.code() == Code::NotFound {
                        SendError::Forgotten
                    } else {
                        SendError::Failed(status.to_string())
                    }
                })
            },
            Self::Http(client) => {
                client
                    .telemetry(telemetry)
                    .await
                    .map(drop)
                    .map_err(|error| {
                        if matches!(error, CcError::NotFound) {
                            SendError::Forgotten
                        } else {
                            SendError::Failed(error.to_string())
                        }
                    })
            },
        }
    }
}
