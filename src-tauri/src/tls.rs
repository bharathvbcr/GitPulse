//! Shared rustls client configuration backed by the `ring` crypto provider and
//! the OS native root certificate store.
//!
//! Used by outbound HTTPS clients (such as `github::forge` and `desktop::updater`)
//! so every TLS connection uses an explicit `ring` provider and WebPKI verification
//! without relying on a process-global default provider or `native-tls` / OpenSSL.

use std::sync::Arc;

use rustls::pki_types::pem;
use rustls_native_certs::ErrorKind;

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
            "tls: {} native root certificate load error(s): {}",
            loaded.errors.len(),
            describe_load_errors(&loaded.errors)
        );
    }
    #[cfg_attr(not(test), allow(unused_mut))]
    let mut certs = loaded.certs;
    #[cfg(test)]
    certs.extend(TEST_ROOTS.lock().unwrap().iter().cloned());
    client_config_from_roots(certs, &loaded.errors)
}

/// Describes root store load errors for a log line or an error message, without any
/// content of the files that were read.
///
/// `SSL_CERT_FILE` and `SSL_CERT_DIR` can name any file, a private key included, and the
/// PEM parser's errors quote what they could not parse: a key whose newlines were lost is
/// one long line, and that whole line is in the error. Both `Debug` and `Display` print
/// it as decimal bytes, so neither is used for a PEM error.
fn describe_load_errors(errors: &[rustls_native_certs::Error]) -> String {
    if errors.is_empty() {
        return "none reported".to_owned();
    }
    errors
        .iter()
        .map(describe_load_error)
        .collect::<Vec<_>>()
        .join("; ")
}

/// One error of [`describe_load_errors`]. `context` is a fixed string in the crate.
fn describe_load_error(error: &rustls_native_certs::Error) -> String {
    let context = error.context;
    match &error.kind {
        // The path is quoted with `Debug`, so a newline in it cannot start a log line.
        ErrorKind::Io { inner, path } => format!("{context}: {inner} at {path:?}"),
        // A Security.framework status and the system's message for it on macOS, and the
        // last OS error on Windows. Neither is built from certificate or file content.
        ErrorKind::Os(inner) => format!("{context}: {inner}"),
        ErrorKind::Pem(inner) => format!("{context}: {}", pem_error_kind(inner)),
        // A kind added by a later version may quote content, so only the context is shown.
        _ => context.to_owned(),
    }
}

/// Names the kind of a PEM error and nothing it carries.
fn pem_error_kind(error: &pem::Error) -> &'static str {
    match error {
        pem::Error::MissingSectionEnd { .. } => "a PEM section has no end marker",
        pem::Error::IllegalSectionStart { .. } => "a PEM section start is malformed",
        pem::Error::Base64Decode(_) => "a PEM section is not valid base64",
        pem::Error::Io(_) => "the PEM data could not be read",
        pem::Error::NoItemsFound => "no PEM section of the expected type",
        pem::Error::SectionTooLarge => "a PEM section is too large",
        _ => "the PEM data could not be parsed",
    }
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

/// The one crypto provider Waylode's TLS uses (spec 004 T-26). rustls deprecates it since
/// 0.23.48 because ring has no post-quantum key exchange. The other provider it offers is
/// aws-lc-rs, another crypto library, and changing to that is a decision of its own.
#[allow(deprecated)]
pub(crate) fn ring_provider() -> rustls::crypto::CryptoProvider {
    rustls::crypto::ring::default_provider()
}

/// Builds the config for a given root set, split from the OS lookup so the fail-closed
/// refusal is testable on every host. `load_errors` is only described in the refusal, and
/// it is taken unformatted so the refusal cannot repeat file content a caller put in text.
pub(super) fn client_config_from_roots(
    certs: Vec<rustls::pki_types::CertificateDer<'static>>,
    load_errors: &[rustls_native_certs::Error],
) -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    let (added, _ignored) = roots.add_parsable_certificates(certs);
    if added == 0 {
        return Err(format!(
            "no usable root certificates in the OS trust store (errors: {})",
            describe_load_errors(load_errors)
        ));
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(ring_provider()))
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
        let ring = ring_provider();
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
        let none = client_config_from_roots(Vec::new(), &[]).expect_err("no roots must be refused");
        assert!(none.contains("OS trust store"), "{none}");
        assert!(none.contains("errors: none reported"), "{none}");
        let garbage = vec![rustls::pki_types::CertificateDer::from(vec![
            0x30, 0x03, 0x01, 0x02, 0x03,
        ])];
        let bad =
            client_config_from_roots(garbage, &[]).expect_err("an unparsable root must be refused");
        assert!(bad.contains("OS trust store"), "{bad}");
    }

    /// Stands in for key material: not a key, and not a word any message would use.
    const KEY_MARKER: &str = "FIXTUREkeyMARKER0123456789";

    /// Fails if `text` holds the marker, as text or as the decimal bytes `Debug` prints.
    fn assert_no_marker(text: &str) {
        let bytes = format!("{:?}", KEY_MARKER.as_bytes());
        assert!(!text.contains(KEY_MARKER), "file content leaked: {text}");
        assert!(
            !text.contains(bytes.trim_matches(['[', ']'])),
            "file content leaked as decimal bytes: {text}"
        );
    }

    /// Loads `content` the way `SSL_CERT_FILE` is loaded. The variable itself is not set:
    /// it is process-wide, and other tests build the same config.
    fn load_file(content: &str) -> rustls_native_certs::CertificateResult {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("ca.pem");
        std::fs::write(&file, content).unwrap();
        let loaded = rustls_native_certs::load_certs_from_paths(Some(&file), None);
        assert!(loaded.certs.is_empty());
        assert_eq!(loaded.errors.len(), 1, "one malformed section, one error");
        loaded
    }

    /// The log line's text and the refusal, which are the two places load errors reach.
    fn reported(loaded: rustls_native_certs::CertificateResult) -> [String; 2] {
        let logged = describe_load_errors(&loaded.errors);
        let refused = client_config_from_roots(loaded.certs, &loaded.errors)
            .expect_err("no certificate was loaded");
        [logged, refused]
    }

    /// `SSL_CERT_FILE` naming a private key whose newlines were lost: the parser reads the
    /// whole key as one marker line and returns it in the error.
    #[test]
    fn tls_load_errors_do_not_quote_a_private_key_file() {
        let begin = format!("-----BEGIN {}-----", "PRIVATE KEY");
        let end = format!("-----END {}-----", "PRIVATE KEY");

        let collapsed = load_file(&format!("{begin} {KEY_MARKER} {end}"));
        assert!(matches!(
            &collapsed.errors[0].kind,
            ErrorKind::Pem(pem::Error::MissingSectionEnd { end_marker })
                if String::from_utf8_lossy(end_marker).contains(KEY_MARKER)
        ));
        for text in reported(collapsed) {
            assert_no_marker(&text);
            assert!(text.contains("failed to read PEM from file"), "{text}");
            assert!(text.contains("a PEM section has no end marker"), "{text}");
        }

        let truncated = load_file(&format!("{begin} {KEY_MARKER}"));
        assert!(matches!(
            &truncated.errors[0].kind,
            ErrorKind::Pem(pem::Error::IllegalSectionStart { line })
                if String::from_utf8_lossy(line).contains(KEY_MARKER)
        ));
        for text in reported(truncated) {
            assert_no_marker(&text);
            assert!(text.contains("failed to read PEM from file"), "{text}");
            assert!(text.contains("a PEM section start is malformed"), "{text}");
        }
    }

    /// Every other PEM error, built by hand: the kind is named and its payload is not.
    #[test]
    fn tls_load_errors_name_only_the_kind_of_a_pem_error() {
        let marker = || KEY_MARKER.to_owned();
        for (error, kind) in [
            (
                pem::Error::Base64Decode(marker()),
                "a PEM section is not valid base64",
            ),
            (
                pem::Error::Io(std::io::Error::other(marker())),
                "the PEM data could not be read",
            ),
            (
                pem::Error::NoItemsFound,
                "no PEM section of the expected type",
            ),
            (pem::Error::SectionTooLarge, "a PEM section is too large"),
        ] {
            let text = describe_load_errors(&[rustls_native_certs::Error {
                context: "reading a fixture",
                kind: ErrorKind::Pem(error),
            }]);
            assert_eq!(text, format!("reading a fixture: {kind}"));
        }
    }

    /// What a user needs to fix the setup stays: the path and the OS error of a file that
    /// cannot be read, the OS's text for a store that cannot be, and every error of several.
    #[test]
    fn tls_load_errors_keep_the_path_and_the_os_error() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("absent.pem");
        let os_error = std::fs::read(&missing).unwrap_err().to_string();
        let mut loaded = rustls_native_certs::load_certs_from_paths(Some(&missing), None);
        assert_eq!(loaded.errors.len(), 1, "{:?}", loaded.errors);
        loaded.errors.push(rustls_native_certs::Error {
            context: "failed to load user trust settings",
            kind: ErrorKind::Os("the store is locked".into()),
        });
        for text in reported(loaded) {
            assert!(text.contains(&format!("{missing:?}")), "{text}");
            assert!(text.contains(&os_error), "{text}");
            assert!(
                text.contains("; failed to load user trust settings: the store is locked"),
                "{text}"
            );
        }
    }
}
