//! Who is calling: the common name (CN) of the hive's client certificate.
//!
//! TLS has already checked that the certificate is signed by our CA; here we
//! only read which hive it was issued to and compare it with the hive ID the
//! caller claims in its messages.

use tonic::{Request, Status};
use x509_parser::prelude::{FromDer as _, X509Certificate};

/// The CN of the client certificate of this connection.
pub fn hive_of<T>(request: &Request<T>) -> Result<String, Status> {
    let certificates = request
        .peer_certs()
        .ok_or_else(|| Status::unauthenticated("no client certificate"))?;
    let leaf = certificates
        .first()
        .ok_or_else(|| Status::unauthenticated("empty client certificate chain"))?;
    common_name(leaf.as_ref())
        .ok_or_else(|| Status::unauthenticated("client certificate has no common name"))
}

/// Fails unless the caller's certificate was issued to `claimed` hive.
pub fn verify<T>(request: &Request<T>, claimed: &str) -> Result<(), Status> {
    let owner = hive_of(request)?;
    if owner == claimed {
        Ok(())
    } else {
        Err(Status::permission_denied(format!(
            "certificate of hive {owner:?} used for hive {claimed:?}"
        )))
    }
}

fn common_name(der: &[u8]) -> Option<String> {
    let (_, certificate) = X509Certificate::from_der(der).ok()?;
    let name = certificate.subject().iter_common_name().next()?;
    name.as_str().ok().map(str::to_owned)
}
