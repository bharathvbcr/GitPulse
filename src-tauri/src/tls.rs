//! Shared rustls client configuration backed by the `ring` crypto provider and
//! the OS native root certificate store.
//!
//! Used by outbound HTTPS clients (such as `github::forge` and `desktop::updater`)
//! so every TLS connection uses an explicit `ring` provider and WebPKI verification
//! without relying on a process-global default provider or `native-tls` / OpenSSL.

use std::sync::Arc;

/// Builds the rustls client configuration using the `ring` provider and OS root store.
///
/// The provider is `ring`, named explicitly so no process-default install is needed
/// (rustls panics at connect time when none is set). Trust anchors are the OS root store,
/// so a CA a user or their organisation installed keeps working. An empty store is an
/// error, never an empty `RootCertStore` that would fail every handshake later, and
/// certificate verification is rustls's default WebPKI verifier: it is never disabled.
pub(crate) fn client_config() -> Result<Arc<rustls::ClientConfig>, String> {
    let loaded = rustls_native_certs::load_native_certs();
    if !loaded.errors.is_empty() {
        log::warn!(
            target: "tls",
            "tls: {} native root certificate load error(s): {:?}",
            loaded.errors.len(),
            loaded.errors
        );
    }
    #[cfg_attr(not(test), allow(unused_mut))]
    let mut certs = loaded.certs;
    #[cfg(test)]
    certs.extend(TEST_ROOTS.lock().unwrap().iter().cloned());
    client_config_from_roots(certs, &format!("{:?}", loaded.errors))
}

/// Roots a test adds so the real client can reach its own local TLS server.
/// Compiled into test builds only.
#[cfg(test)]
pub(crate) static TEST_ROOTS: std::sync::Mutex<Vec<rustls::pki_types::CertificateDer<'static>>> =
    std::sync::Mutex::new(Vec::new());

/// Builds a `reqwest::ClientBuilder` backed by the shared rustls (`ring` + OS roots)
/// TLS configuration. Required because `reqwest` is compiled with `rustls-no-provider`.
pub(crate) fn rustls_http_client_builder() -> Result<reqwest::ClientBuilder, String> {
    let tls = client_config()?;
    Ok(reqwest::Client::builder().use_preconfigured_tls(rustls::ClientConfig::clone(&tls)))
}

/// Builds the config for a given root set, split from the OS lookup so the fail-closed
/// refusal is testable on every host. `load_errors` is only text for the refusal.
pub(super) fn client_config_from_roots(
    certs: Vec<rustls::pki_types::CertificateDer<'static>>,
    load_errors: &str,
) -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    let (added, _ignored) = roots.add_parsable_certificates(certs);
    if added == 0 {
        return Err(format!(
            "no usable root certificates in the OS trust store (errors: {load_errors})"
        ));
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| format!("protocol versions: {e}"))?
    .with_root_certificates(roots)
    .with_no_client_auth();
    Ok(Arc::new(config))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Spec 004 T-26: the TLS stack is rustls with the `ring` provider and the OS
    /// root store, and `native-tls` (Security.framework / OpenSSL) is out of the dependency graph.
    #[test]
    fn tls_stack_is_rustls() {
        let lock = include_str!("../Cargo.lock");
        assert!(
            !lock.contains("name = \"native-tls\"\n"),
            "Cargo.lock still resolves native-tls; outbound TLS must use rustls"
        );
        assert!(
            lock.contains("name = \"rustls\"\n"),
            "Cargo.lock does not resolve rustls"
        );
    }

    /// The config built from the OS roots is ring's. A host with no CA bundle (a bare
    /// Linux image without `ca-certificates`) fails here, loudly, rather than passing without
    /// having checked the provider: macOS, Windows and CI images always have roots.
    #[test]
    fn tls_client_config_uses_ring_and_the_os_roots() {
        let config = client_config()
            .unwrap_or_else(|e| panic!("this host has no OS root certificates to test with: {e}"));
        let ring = rustls::crypto::ring::default_provider();
        assert_eq!(
            config.crypto_provider().cipher_suites,
            ring.cipher_suites,
            "TLS client must use the ring crypto provider"
        );
        assert_eq!(
            config.crypto_provider().kx_groups.len(),
            ring.kx_groups.len(),
            "TLS client must use ring's key exchange groups"
        );
    }

    /// An empty or unparsable root set is a refusal, never an empty trust store that would fail
    /// every handshake later. Host-independent: the roots are supplied.
    #[test]
    fn tls_refuses_when_there_are_no_usable_roots() {
        let none =
            client_config_from_roots(Vec::new(), "[]").expect_err("no roots must be refused");
        assert!(none.contains("OS trust store"), "{none}");
        let garbage = vec![rustls::pki_types::CertificateDer::from(vec![
            0x30, 0x03, 0x01, 0x02, 0x03,
        ])];
        let bad = client_config_from_roots(garbage, "[]")
            .expect_err("an unparsable root must be refused");
        assert!(bad.contains("OS trust store"), "{bad}");
    }
}
