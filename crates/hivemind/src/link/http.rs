//! Directly to Communication Control over HTTP, like the lecturer's hive:
//! the hive registers with its own address, and CC calls its API back
//! (`POST /api/v1/command`, see `api.rs`).

use hive_protocol::{
    cc::{ConnectRequest, Interference, OperationalArea},
    client::{CcClient, CcError},
};

use crate::config::CcConfig;

#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error(transparent)]
    Cc(#[from] CcError),
    #[error("Communication Control refused the connection")]
    Refused,
}

/// How to reach CC and how CC reaches the hive; built once at start.
#[derive(Debug, Clone)]
pub struct Direct {
    client: CcClient,
    scheme: String,
    host: String,
    port: u16,
}

impl Direct {
    /// `port` is the port the hive's API actually listens on: CC calls it,
    /// unless the config names another one (`callback_port`).
    pub fn new(config: &CcConfig, port: u16) -> anyhow::Result<Self> {
        let port = config.callback_port.unwrap_or(port);
        Ok(Self {
            client: CcClient::new(config.url.clone(), config.request_timeout)?,
            scheme: config.callback_scheme.clone(),
            host: config.callback_host.clone(),
            port,
        })
    }

    /// `POST /api/v1/hive/connect` (HM-1, HM-2).
    pub async fn connect(
        &self, hive_id: &str,
    ) -> Result<(OperationalArea, Vec<Interference>), HttpError> {
        let request = ConnectRequest {
            hive_schema: self.scheme.clone(),
            hive_ip: self.host.clone(),
            hive_port: self.port,
            hive_id: hive_id.to_owned(),
        };
        let response = self.client.connect(&request).await?;
        if !response.connect_result {
            return Err(HttpError::Refused);
        }
        Ok((response.operational_area, response.interferences))
    }

    pub fn client(&self) -> CcClient {
        self.client.clone()
    }
}
