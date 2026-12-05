//! A private certificate authority (CA) for mutual TLS between hives and
//! cc-gateway.
//!
//! - The CA certificate is given to both sides: each trusts only certificates
//!   signed by it.
//! - The gateway gets a **server** certificate with the DNS names / IPs hives
//!   connect to (subject alternative names, SAN).
//! - Each hive gets a **client** certificate whose common name (CN) is its
//!   hive ID; the gateway checks it against the ID in the hive's messages.
//!
//! Keys are ECDSA P-256.

use jiff::{Span, ZonedDateTime, civil::Date};
use rcgen::{
    BasicConstraints, CertificateParams, DnType, ExtendedKeyUsagePurpose, IsCa, Issuer,
    KeyPair, KeyUsagePurpose, date_time_ymd,
};

/// How long certificates are valid.
const CA_VALIDITY_YEARS: i64 = 2;
const LEAF_VALIDITY_YEARS: i64 = 1;
/// Organization written into every certificate.
const ORGANIZATION: &str = "HiveMind Emulator";

#[derive(Debug, thiserror::Error)]
pub enum CertError {
    #[error(transparent)]
    Rcgen(#[from] rcgen::Error),
    #[error("date out of range: {0}")]
    Date(#[from] jiff::Error),
    #[error("a server certificate needs at least one DNS name or IP")]
    NoSubjectAltNames,
}

/// A certificate and its private key, PEM-encoded.
#[derive(Debug, Clone)]
pub struct Pem {
    pub cert: String,
    pub key: String,
}

/// The CA: signs server and client certificates.
pub struct Authority {
    issuer: Issuer<'static, KeyPair>,
    cert: String,
}

impl Authority {
    /// Creates a new self-signed CA.
    pub fn generate(common_name: &str) -> Result<(Self, Pem), CertError> {
        let mut params = CertificateParams::new(Vec::<String>::new())?;
        params.is_ca = IsCa::Ca(BasicConstraints::Constrained(0));
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params
            .distinguished_name
            .push(DnType::OrganizationName, ORGANIZATION);
        params.key_usages = vec![KeyUsagePurpose::KeyCertSign, KeyUsagePurpose::CrlSign];
        set_validity(&mut params, CA_VALIDITY_YEARS)?;

        let key = KeyPair::generate()?;
        let cert = params.self_signed(&key)?.pem();
        let pem = Pem {
            cert: cert.clone(),
            key: key.serialize_pem(),
        };
        Ok((
            Self {
                issuer: Issuer::new(params, key),
                cert,
            },
            pem,
        ))
    }

    /// Loads an existing CA to sign more certificates (e.g. for a new hive).
    pub fn load(cert_pem: &str, key_pem: &str) -> Result<Self, CertError> {
        let key = KeyPair::from_pem(key_pem)?;
        let issuer = Issuer::from_ca_cert_pem(cert_pem, key)?;
        Ok(Self {
            issuer,
            cert: cert_pem.to_owned(),
        })
    }

    /// The CA certificate (PEM) that both sides trust.
    pub fn cert_pem(&self) -> &str {
        &self.cert
    }

    /// A server certificate valid for `subject_alt_names` (DNS names or IPs).
    pub fn server(
        &self, common_name: &str, subject_alt_names: &[String],
    ) -> Result<Pem, CertError> {
        if subject_alt_names.is_empty() {
            return Err(CertError::NoSubjectAltNames);
        }
        self.leaf(
            common_name,
            subject_alt_names.to_vec(),
            ExtendedKeyUsagePurpose::ServerAuth,
        )
    }

    /// A client certificate of a hive: CN = `hive_id`.
    pub fn client(&self, hive_id: &str) -> Result<Pem, CertError> {
        self.leaf(hive_id, Vec::new(), ExtendedKeyUsagePurpose::ClientAuth)
    }

    fn leaf(
        &self, common_name: &str, subject_alt_names: Vec<String>,
        usage: ExtendedKeyUsagePurpose,
    ) -> Result<Pem, CertError> {
        let mut params = CertificateParams::new(subject_alt_names)?;
        params
            .distinguished_name
            .push(DnType::CommonName, common_name);
        params
            .distinguished_name
            .push(DnType::OrganizationName, ORGANIZATION);
        params.key_usages = vec![KeyUsagePurpose::DigitalSignature];
        params.extended_key_usages = vec![usage];
        params.use_authority_key_identifier_extension = true;
        set_validity(&mut params, LEAF_VALIDITY_YEARS)?;

        let key = KeyPair::generate()?;
        let cert = params.signed_by(&key, &self.issuer)?.pem();
        Ok(Pem {
            cert,
            key: key.serialize_pem(),
        })
    }
}

/// From yesterday (tolerates clocks that are a bit behind) for `years`.
fn set_validity(params: &mut CertificateParams, years: i64) -> Result<(), CertError> {
    let today = ZonedDateTime::now().date();
    let start = today.yesterday()?;
    let end = today.checked_add(Span::new().years(years))?;
    params.not_before = {
        let (year, month, day) = ymd(start);
        date_time_ymd(year, month, day)
    };
    params.not_after = {
        let (year, month, day) = ymd(end);
        date_time_ymd(year, month, day)
    };
    Ok(())
}

/// The arguments of `rcgen::date_time_ymd`; a jiff date is always valid,
/// which is all that function needs.
fn ymd(date: Date) -> (i32, u8, u8) {
    (
        i32::from(date.year()),
        date.month().unsigned_abs(),
        date.day().unsigned_abs(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn issues_server_and_client_certificates() {
        let (ca, ca_pem) = Authority::generate("Test CA").unwrap();
        let server = ca
            .server("cc-gateway", &["localhost".into(), "127.0.0.1".into()])
            .unwrap();
        let client = ca.client("1").unwrap();

        for pem in [&ca_pem, &server, &client] {
            assert!(pem.cert.starts_with("-----BEGIN CERTIFICATE-----"));
            assert!(pem.key.starts_with("-----BEGIN PRIVATE KEY-----"));
        }
    }

    #[test]
    fn loaded_ca_keeps_signing() {
        let (_, ca_pem) = Authority::generate("Test CA").unwrap();

        let loaded = Authority::load(&ca_pem.cert, &ca_pem.key).unwrap();

        assert!(loaded.client("2").is_ok());
        assert_eq!(loaded.cert_pem(), ca_pem.cert);
    }

    #[test]
    fn server_needs_a_name() {
        let (ca, _) = Authority::generate("Test CA").unwrap();

        assert!(matches!(
            ca.server("cc-gateway", &[]),
            Err(CertError::NoSubjectAltNames)
        ));
    }
}
