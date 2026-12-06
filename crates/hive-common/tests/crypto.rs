//! `observability::init` installs the crypto provider of rustls. Without it,
//! with `OTEL_EXPORTER_OTLP_ENDPOINT` set, the OTLP exporters' HTTP client
//! panicked at start-up and every container in Docker Compose crashed.
//! (Its own test binary: `init` installs the global tracing subscriber.)

use hive_common::observability::{Service, init};
use rustls::crypto::CryptoProvider;

#[test]
fn init_installs_the_crypto_provider_first() {
    assert!(CryptoProvider::get_default().is_none());

    let _observability = init(&Service {
        name: "crypto-test",
        version: "0",
        instance: "1".into(),
    });

    assert!(CryptoProvider::get_default().is_some());
}
