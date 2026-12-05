//! Layered configuration: defaults → TOML file → `GATEWAY_*` environment
//! variables (`__` for nesting), like the hive's.

use std::{
    net::{IpAddr, Ipv4Addr, SocketAddr},
    ops::RangeInclusive,
    path::Path,
    time::Duration,
};

use figment::{
    Figment,
    providers::{Env, Format, Toml},
};
use serde::Deserialize;
use url::Url;

pub const ENV_PREFIX: &str = "GATEWAY_";
pub const CONFIG_PATH_ENV: &str = "GATEWAY_CONFIG";
pub const DEFAULT_CONFIG_PATH: &str = "config/gateway.toml";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default)]
    pub grpc: GrpcConfig,
    pub tls: TlsConfig,
    pub cc: CcConfig,
    pub callback: CallbackConfig,
}

/// The HiveLink server hives connect to.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GrpcConfig {
    #[serde(default = "default_grpc_listen")]
    pub listen: SocketAddr,
}

/// PEM files for mutual TLS.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    /// The gateway's server certificate and key.
    pub cert: String,
    pub key: String,
    /// CA that signed the hives' client certificates.
    pub client_ca: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CcConfig {
    /// Base URL of Communication Control, e.g. `http://cc:8080`.
    pub url: Url,
    #[serde(default = "default_request_timeout", with = "humantime_serde")]
    pub request_timeout: Duration,
}

/// How Communication Control calls hives back through the gateway: every hive
/// gets its own port from `first_port..=last_port` (see `docs/protocol.md`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallbackConfig {
    /// `HiveSchema` sent to CC.
    #[serde(default = "default_scheme")]
    pub scheme: String,
    /// `HiveIP` sent to CC: the gateway's address as CC sees it.
    pub host: String,
    #[serde(default = "default_first_port")]
    pub first_port: u16,
    #[serde(default = "default_last_port")]
    pub last_port: u16,
    /// Local address the callback ports are opened on.
    #[serde(default = "default_bind")]
    pub bind: IpAddr,
    /// How long CC waits for the hive's answer to a command (then 504).
    #[serde(default = "default_reply_timeout", with = "humantime_serde")]
    pub reply_timeout: Duration,
}

impl CallbackConfig {
    pub const fn ports(&self) -> RangeInclusive<u16> {
        self.first_port..=self.last_port
    }
}

impl Default for GrpcConfig {
    fn default() -> Self {
        Self {
            listen: default_grpc_listen(),
        }
    }
}

fn default_grpc_listen() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], 50051))
}

fn default_scheme() -> String {
    "http".to_owned()
}

const fn default_first_port() -> u16 {
    6000
}

const fn default_last_port() -> u16 {
    6099
}

const fn default_bind() -> IpAddr {
    IpAddr::V4(Ipv4Addr::UNSPECIFIED)
}

const fn default_reply_timeout() -> Duration {
    Duration::from_secs(5)
}

const fn default_request_timeout() -> Duration {
    Duration::from_secs(5)
}

impl Config {
    /// Reads the file named by [`CONFIG_PATH_ENV`] (or [`DEFAULT_CONFIG_PATH`])
    /// and the `GATEWAY_*` environment variables.
    pub fn load() -> Result<Self, Box<figment::Error>> {
        let path = std::env::var(CONFIG_PATH_ENV)
            .unwrap_or_else(|_| DEFAULT_CONFIG_PATH.to_owned());
        Self::figment(path.as_ref()).extract().map_err(Box::new)
    }

    fn figment(path: &Path) -> Figment {
        Figment::new()
            .merge(Toml::file(path))
            .merge(Env::prefixed(ENV_PREFIX).ignore(&["CONFIG"]).split("__"))
    }
}

#[cfg(test)]
#[expect(
    clippy::result_large_err,
    reason = "figment::Jail closures must return figment::Error"
)]
mod tests {
    use figment::Jail;

    use super::*;

    const EXAMPLE: &str = include_str!("../../../config/gateway.example.toml");

    #[test]
    fn example_file_is_valid() {
        Jail::expect_with(|jail| {
            jail.create_file("gateway.toml", EXAMPLE)?;

            let config: Config =
                Config::figment(&jail.directory().join("gateway.toml")).extract()?;

            assert_eq!(config.callback.ports(), 6000..=6099);
            assert_eq!(config.cc.request_timeout, Duration::from_secs(5));
            Ok(())
        });
    }

    #[test]
    fn environment_overrides_file() {
        Jail::expect_with(|jail| {
            jail.create_file("gateway.toml", EXAMPLE)?;
            jail.set_env("GATEWAY_CC__URL", "http://13.51.141.194:8080");
            jail.set_env("GATEWAY_CALLBACK__FIRST_PORT", "7000");

            let config: Config =
                Config::figment(&jail.directory().join("gateway.toml")).extract()?;

            assert_eq!(config.cc.url.as_str(), "http://13.51.141.194:8080/");
            assert_eq!(config.callback.first_port, 7000);
            Ok(())
        });
    }
}
