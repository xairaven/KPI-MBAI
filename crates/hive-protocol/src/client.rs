//! HTTP client of Communication Control, used by the gateway and by a hive
//! in the direct HTTP mode.

use std::time::Duration;

use crate::cc::{ConnectRequest, ConnectResponse, Telemetry, TelemetryResponse};
use reqwest::{Client, Response, StatusCode};
use serde::{Serialize, de::DeserializeOwned};
use url::Url;

/// What went wrong, in the terms the hive reacts to.
#[derive(Debug, thiserror::Error)]
pub enum CcError {
    /// CC cannot be reached, timed out or answered 5xx: try again later.
    #[error("Communication Control unavailable: {0}")]
    Unavailable(String),
    /// CC does not know the hive (e.g. it restarted): connect again.
    #[error("Communication Control does not know the hive")]
    NotFound,
    /// CC refused the request (4xx): retrying the same request will not help.
    #[error("Communication Control rejected the request: {0}")]
    Rejected(StatusCode),
    /// CC answered 2xx with a body we cannot read.
    #[error("unexpected answer from Communication Control: {0}")]
    BadResponse(String),
}

#[derive(Debug, Clone)]
pub struct CcClient {
    http: Client,
    /// Always ends with `/`, so `join` appends instead of replacing.
    base: Url,
}

impl CcClient {
    pub fn new(mut base: Url, timeout: Duration) -> Result<Self, reqwest::Error> {
        install_crypto_provider();
        if !base.path().ends_with('/') {
            base.set_path(&format!("{}/", base.path()));
        }
        let http = Client::builder().timeout(timeout).build()?;
        Ok(Self { http, base })
    }

    /// `POST /api/v1/hive/connect` (HM-1, HM-2).
    pub async fn connect(
        &self, request: &ConnectRequest,
    ) -> Result<ConnectResponse, CcError> {
        let response = self.post("api/v1/hive/connect", request).await?;
        read_json(response).await
    }

    /// `POST /api/v1/hive/telemetry` (HM-3).
    pub async fn telemetry(
        &self, telemetry: &Telemetry,
    ) -> Result<TelemetryResponse, CcError> {
        let response = self.post("api/v1/hive/telemetry", telemetry).await?;
        read_json(response).await
    }

    /// Liveness probe (HM-9): CC has no ping endpoint, so a cheap read request
    /// stands in for it.
    pub async fn probe(&self) -> Result<(), CcError> {
        let url = self.url("api/v1/client/area")?;
        let response = self.http.get(url).send().await.map_err(unavailable)?;
        check_status(response).map(drop)
    }

    async fn post(
        &self, path: &str, body: &(impl Serialize + Sync),
    ) -> Result<Response, CcError> {
        let url = self.url(path)?;
        let response = self
            .http
            .post(url)
            .json(body)
            .send()
            .await
            .map_err(unavailable)?;
        check_status(response)
    }

    fn url(&self, path: &str) -> Result<Url, CcError> {
        self.base
            .join(path)
            .map_err(|error| CcError::BadResponse(error.to_string()))
    }
}

/// rustls needs one process-wide crypto provider for HTTPS: ring, the one
/// tonic uses too. Installing it twice is harmless (the second call fails).
#[expect(
    deprecated,
    reason = "ring lacks post-quantum key exchange; tonic's TLS here uses ring as well"
)]
fn install_crypto_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}

fn check_status(response: Response) -> Result<Response, CcError> {
    let status = response.status();
    if status.is_success() {
        Ok(response)
    } else if status == StatusCode::NOT_FOUND {
        Err(CcError::NotFound)
    } else if status.is_server_error() {
        Err(CcError::Unavailable(status.to_string()))
    } else {
        Err(CcError::Rejected(status))
    }
}

async fn read_json<T: DeserializeOwned>(response: Response) -> Result<T, CcError> {
    response
        .json()
        .await
        .map_err(|error| CcError::BadResponse(error.to_string()))
}

#[expect(
    clippy::needless_pass_by_value,
    reason = "used as map_err(unavailable)"
)]
fn unavailable(error: reqwest::Error) -> CcError {
    CcError::Unavailable(error.to_string())
}
