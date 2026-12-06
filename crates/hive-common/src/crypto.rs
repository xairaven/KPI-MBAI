//! The process-wide crypto provider of rustls.
//!
//! reqwest is built with rustls but without a bundled provider (see the
//! workspace `Cargo.toml`), so every HTTP client, ours or the OTLP exporters',
//! panics at creation unless a provider is installed first. Both services call
//! [`install_provider`] at the very start, through `observability::init`.

/// Installs ring, the provider tonic uses as well. Installing it again is
/// harmless: the second call fails and the first provider stays.
#[expect(
    deprecated,
    reason = "ring lacks post-quantum key exchange; tonic's TLS here uses ring as well"
)]
pub fn install_provider() {
    let _ = rustls::crypto::ring::default_provider().install_default();
}
