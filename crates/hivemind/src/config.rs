//! Layered configuration: defaults → TOML file → environment variables.
//!
//! The file is optional (in a container the environment alone is enough).
//! Environment variables use the prefix `HIVEMIND_` and `__` for nesting:
//! `HIVEMIND_LINK__GATEWAY__URL` overrides `[link.gateway] url`.

use std::{net::SocketAddr, path::Path, time::Duration};

use figment::{
    Figment,
    providers::{Env, Format, Toml},
};
use hive_protocol::cc::Location;
use serde::Deserialize;
use url::Url;

/// Prefix of environment variables that override the file.
pub const ENV_PREFIX: &str = "HIVEMIND_";
/// Environment variable with the path of the TOML file.
pub const CONFIG_PATH_ENV: &str = "HIVEMIND_CONFIG";
/// Used when [`CONFIG_PATH_ENV`] is not set.
pub const DEFAULT_CONFIG_PATH: &str = "config/hivemind.toml";

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    pub hive: HiveConfig,
    pub link: LinkConfig,
    #[serde(default)]
    pub api: ApiConfig,
    #[serde(default)]
    pub retry: RetryConfig,
    #[serde(default)]
    pub movement: MovementConfig,
    #[serde(default)]
    pub avoidance: AvoidanceConfig,
    #[serde(default)]
    pub overrides: Overrides,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HiveConfig {
    /// Unique hive ID; with mTLS it must equal the CN of the client certificate.
    #[serde(deserialize_with = "string_or_number")]
    pub id: String,
    /// Start position; if absent, the area center from CC.
    pub initial_location: Option<Coordinates>,
}

/// A point in the config file (`{ latitude = …, longitude = … }`); the CC
/// type [`Location`] uses PascalCase names.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Coordinates {
    pub latitude: f64,
    pub longitude: f64,
}

impl From<Coordinates> for Location {
    fn from(value: Coordinates) -> Self {
        Self {
            latitude: value.latitude,
            longitude: value.longitude,
        }
    }
}

/// How the hive reaches Communication Control. An enum, so a gRPC hive
/// without gateway settings cannot even be written down.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "transport", rename_all = "lowercase")]
pub enum LinkConfig {
    /// Through cc-gateway (HiveLink gRPC + mTLS).
    Grpc { gateway: GatewayConfig },
    /// Directly to CC over HTTP, like the lecturer's hive.
    Http { cc: CcConfig },
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GatewayConfig {
    pub url: Url,
    pub tls: TlsConfig,
}

/// PEM for mutual TLS. Each of `ca`, `cert`, `key` is either a file path or
/// the PEM itself (starting with `-----BEGIN`), e.g. from an environment
/// variable filled from a cloud secret.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct TlsConfig {
    /// CA that signed the gateway's certificate.
    pub ca: String,
    /// The hive's client certificate and key.
    pub cert: String,
    pub key: String,
    /// The name the gateway's certificate must carry, when the URL holds
    /// another one (e.g. an IP address): `https://13.51.0.1:50051` with
    /// `domain = "cc-gateway"`.
    #[serde(default)]
    pub domain: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CcConfig {
    /// Base URL of CC, e.g. `http://cc:8080`.
    pub url: Url,
    /// Scheme, host and port CC uses to call the hive back (`HiveSchema`,
    /// `HiveIP`, `HivePort`). The port defaults to the one the API listens on;
    /// behind a proxy or a cloud ingress it is the public one (e.g. 443).
    #[serde(default = "default_callback_scheme")]
    pub callback_scheme: String,
    pub callback_host: String,
    #[serde(default)]
    pub callback_port: Option<u16>,
    #[serde(default = "default_request_timeout", with = "humantime_serde")]
    pub request_timeout: Duration,
}

/// The hive's own HTTP API (`/api/v1/ping`, `/state`, `/telemetry`, and
/// `/command` in direct mode).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApiConfig {
    #[serde(default = "default_listen")]
    pub listen: SocketAddr,
}

/// Exponential backoff with jitter for connecting (HM-1).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RetryConfig {
    #[serde(default = "default_min_delay", with = "humantime_serde")]
    pub min_delay: Duration,
    #[serde(default = "default_max_delay", with = "humantime_serde")]
    pub max_delay: Duration,
}

/// Movement emulation (HM-5).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MovementConfig {
    /// How often the position is updated; each step covers `speed × dt`.
    #[serde(default = "default_tick", with = "humantime_serde")]
    pub tick: Duration,
}

impl Default for MovementConfig {
    fn default() -> Self {
        Self {
            tick: default_tick(),
        }
    }
}

const fn default_tick() -> Duration {
    Duration::from_secs(1)
}

/// EW zone avoidance.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AvoidanceConfig {
    /// Extra distance kept from every zone, km.
    #[serde(default = "default_margin_km")]
    pub margin_km: f64,
}

impl Default for AvoidanceConfig {
    fn default() -> Self {
        Self {
            margin_km: default_margin_km(),
        }
    }
}

const fn default_margin_km() -> f64 {
    0.1
}

/// Values that replace the ones from CC, e.g. a short telemetry interval
/// for demos (CC sends 30 s).
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Overrides {
    #[serde(default, with = "humantime_serde")]
    pub telemetry_interval: Option<Duration>,
    #[serde(default, with = "humantime_serde")]
    pub ping_interval: Option<Duration>,
    /// Kilometers per hour, like the speed CC sends.
    pub speed: Option<f64>,
}

impl Default for ApiConfig {
    fn default() -> Self {
        Self {
            listen: default_listen(),
        }
    }
}

impl Default for RetryConfig {
    fn default() -> Self {
        Self {
            min_delay: default_min_delay(),
            max_delay: default_max_delay(),
        }
    }
}

/// Figment parses environment values like TOML, so `HIVEMIND_HIVE__ID=1`
/// arrives as the number 1. IDs are strings in CC, so accept both.
fn string_or_number<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<String, D::Error> {
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Raw {
        Text(String),
        Number(u64),
    }

    Ok(match Raw::deserialize(deserializer)? {
        Raw::Text(text) => text,
        Raw::Number(number) => number.to_string(),
    })
}

fn default_listen() -> SocketAddr {
    SocketAddr::from(([0, 0, 0, 0], 5149))
}

fn default_callback_scheme() -> String {
    "http".to_owned()
}

const fn default_request_timeout() -> Duration {
    Duration::from_secs(5)
}

const fn default_min_delay() -> Duration {
    Duration::from_secs(1)
}

const fn default_max_delay() -> Duration {
    Duration::from_secs(30)
}

impl Config {
    /// Reads the file named by [`CONFIG_PATH_ENV`] (or [`DEFAULT_CONFIG_PATH`])
    /// and the `HIVEMIND_*` environment variables.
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

    const EXAMPLE: &str = include_str!("../../../config/hivemind.example.toml");

    fn load_in(jail: &Jail) -> Result<Config, figment::Error> {
        Config::figment(&jail.directory().join("hivemind.toml")).extract()
    }

    #[test]
    fn example_file_is_valid() {
        Jail::expect_with(|jail| {
            jail.create_file("hivemind.toml", EXAMPLE)?;

            let config = load_in(jail)?;

            assert_eq!(config.hive.id, "1");
            assert!(matches!(config.link, LinkConfig::Grpc { .. }));
            Ok(())
        });
    }

    #[test]
    fn defaults_fill_optional_sections() {
        Jail::expect_with(|jail| {
            jail.create_file(
                "hivemind.toml",
                r#"
                [hive]
                id = "7"

                [link]
                transport = "http"
                cc = { url = "http://cc:8080", callback_host = "hive-7" }
                "#,
            )?;

            let config = load_in(jail)?;

            assert_eq!(config.api.listen, default_listen());
            assert_eq!(config.retry, RetryConfig::default());
            assert_eq!(config.overrides, Overrides::default());
            let LinkConfig::Http { cc } = config.link else {
                panic!("expected http transport");
            };
            assert_eq!(cc.callback_scheme, "http");
            assert_eq!(cc.request_timeout, Duration::from_secs(5));
            Ok(())
        });
    }

    #[test]
    fn environment_overrides_file() {
        Jail::expect_with(|jail| {
            jail.create_file("hivemind.toml", EXAMPLE)?;
            jail.set_env("HIVEMIND_HIVE__ID", "42");
            jail.set_env("HIVEMIND_OVERRIDES__TELEMETRY_INTERVAL", "2s");
            jail.set_env("HIVEMIND_LINK__GATEWAY__URL", "https://gw.example:50051");

            let config = load_in(jail)?;

            assert_eq!(config.hive.id, "42");
            assert_eq!(
                config.overrides.telemetry_interval,
                Some(Duration::from_secs(2))
            );
            let LinkConfig::Grpc { gateway } = config.link else {
                panic!("expected grpc transport");
            };
            assert_eq!(gateway.url.as_str(), "https://gw.example:50051/");
            Ok(())
        });
    }

    #[test]
    fn environment_alone_is_enough() {
        Jail::expect_with(|jail| {
            jail.set_env("HIVEMIND_HIVE__ID", "3");
            jail.set_env("HIVEMIND_LINK__TRANSPORT", "http");
            jail.set_env("HIVEMIND_LINK__CC__URL", "http://cc:8080");
            jail.set_env("HIVEMIND_LINK__CC__CALLBACK_HOST", "hive-3");

            let config = load_in(jail)?;

            assert_eq!(config.hive.id, "3");
            Ok(())
        });
    }

    #[test]
    fn grpc_without_gateway_is_rejected() {
        Jail::expect_with(|jail| {
            jail.create_file(
                "hivemind.toml",
                "[hive]\nid = \"1\"\n[link]\ntransport = \"grpc\"\n",
            )?;

            let error = load_in(jail).unwrap_err();

            assert!(error.to_string().contains("gateway"), "{error}");
            Ok(())
        });
    }

    #[test]
    fn typo_is_reported_with_its_path() {
        Jail::expect_with(|jail| {
            jail.create_file(
                "hivemind.toml",
                r#"
                [hive]
                id = "1"

                [link]
                transport = "http"
                cc = { url = "http://cc:8080", callback_host = "hive-1" }

                [retry]
                max_dely = "5s"
                "#,
            )?;

            let error = load_in(jail).unwrap_err();

            assert!(error.to_string().contains("max_dely"), "{error}");
            Ok(())
        });
    }
}
