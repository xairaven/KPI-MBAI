//! How the hive reaches Communication Control: through cc-gateway (gRPC) or
//! directly (HTTP). Everything above this module is the same for both.

pub mod grpc;
pub mod http;

use hive_protocol::{
    cc::{Interference, OperationalArea},
    client::{CcClient, CcError},
    hivelink::GatewayMessage,
};
use tonic::{Code, Streaming};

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
        match self {
            Self::Grpc(caller) => {
                caller.ping().await.map_err(|status| status.to_string())
            },
            Self::Http(client) => client.probe().await.map_err(|error| error.to_string()),
        }
    }
}
