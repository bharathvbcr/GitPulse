//! Feature-gated Enterprise audit transports (Space relay & host-direct SIEM TLS/HTTP/S3).
//!
//! Compiled **only** when the `enterprise-siem` Cargo feature is enabled (Labs builds).
//! Primary builds keep `enterprise-siem` disabled so zero HTTP/TLS dependencies enter `waylode-audit`.

use crate::chain::sha256_hex;
use serde::{Deserialize, Serialize};
use std::sync::Arc;

/// Exponential backoff parameters for transient SIEM delivery errors.
pub const SIEM_BACKOFF_BASE_SECS: i64 = 15;
pub const SIEM_BACKOFF_MAX_SECS: i64 = 3600;

/// Request payload for uploading a hash-chained batch to a Space relay.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditBatchUploadRequest {
    pub repo_path: String,
    pub space_id: String,
    #[serde(default)]
    pub since_ts: Option<String>,
    #[serde(default)]
    pub limit: Option<u32>,
    #[serde(default)]
    pub start_seq: Option<i64>,
    #[serde(default)]
    pub prev_sha256: Option<String>,
}

/// Result returned after uploading a hash-chained batch to a Space relay.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditBatchUploadResult {
    pub space_id: String,
    pub accepted: usize,
    pub head_seq: i64,
    pub head_sha256: String,
}

/// One hash-chained audit event item uploaded to `POST /v1/spaces/{id}/audit-events`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RelayAuditEventItem {
    pub seq: i64,
    pub payload_json: String,
    pub sha256: String,
    pub prev_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created_at: Option<String>,
}

/// Classification of SIEM transport delivery errors for retry backoff decisions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SiemDeliveryError {
    /// Transient network / 5xx / 429 error eligible for exponential retry backoff.
    Transient(String),
    /// Permanent configuration, TLS pin mismatch, or 4xx auth error.
    Permanent(String),
}

impl std::fmt::Display for SiemDeliveryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Transient(msg) | Self::Permanent(msg) => f.write_str(msg),
        }
    }
}

/// Computes exponential retry backoff in seconds for transient SIEM delivery errors.
pub fn compute_siem_backoff_secs(consecutive_failures: u32) -> i64 {
    if consecutive_failures == 0 {
        return 0;
    }
    let shift = consecutive_failures.saturating_sub(1).min(10);
    SIEM_BACKOFF_BASE_SECS
        .saturating_mul(1i64 << shift)
        .min(SIEM_BACKOFF_MAX_SECS)
}

/// Standard WebPKI TLS verifier with optional SHA-256 leaf certificate pin enforcement.
#[derive(Debug)]
struct PinnedCertVerifier {
    inner: Arc<rustls::client::WebPkiServerVerifier>,
    expected_sha256_hex: Option<String>,
}

impl rustls::client::danger::ServerCertVerifier for PinnedCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &rustls::pki_types::CertificateDer<'_>,
        intermediates: &[rustls::pki_types::CertificateDer<'_>],
        server_name: &rustls::pki_types::ServerName<'_>,
        ocsp_response: &[u8],
        now: rustls::pki_types::UnixTime,
    ) -> Result<rustls::client::danger::ServerCertVerified, rustls::Error> {
        let verified = self.inner.verify_server_cert(
            end_entity,
            intermediates,
            server_name,
            ocsp_response,
            now,
        )?;
        if let Some(expected) = &self.expected_sha256_hex {
            let actual = sha256_hex(end_entity.as_ref());
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(rustls::Error::General(format!(
                    "TLS certificate pin mismatch (expected {expected}, got {actual})"
                )));
            }
        }
        Ok(verified)
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls12_signature(message, cert, dss)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &rustls::pki_types::CertificateDer<'_>,
        dss: &rustls::DigitallySignedStruct,
    ) -> Result<rustls::client::danger::HandshakeSignatureValid, rustls::Error> {
        self.inner.verify_tls13_signature(message, cert, dss)
    }

    fn supported_verify_schemes(&self) -> Vec<rustls::SignatureScheme> {
        self.inner.supported_verify_schemes()
    }
}

/// Builds a rustls `ClientConfig` backed by OS native root certificates and optional leaf SHA-256 pinning.
pub fn build_siem_tls_config(
    cert_pin_sha256: Option<&str>,
) -> Result<Arc<rustls::ClientConfig>, SiemDeliveryError> {
    let loaded = rustls_native_certs::load_native_certs();
    let mut roots = rustls::RootCertStore::empty();
    let (added, _) = roots.add_parsable_certificates(loaded.certs);
    if added == 0 {
        return Err(SiemDeliveryError::Permanent(
            "No usable root certificates found in OS trust store for SIEM TLS.".into(),
        ));
    }
    #[allow(deprecated)]
    let provider = Arc::new(rustls::crypto::ring::default_provider());
    let webpki = rustls::client::WebPkiServerVerifier::builder_with_provider(
        Arc::new(roots),
        Arc::clone(&provider),
    )
    .build()
    .map_err(|e| SiemDeliveryError::Permanent(format!("Could not build TLS verifier: {e}")))?;

    let verifier = Arc::new(PinnedCertVerifier {
        inner: webpki,
        expected_sha256_hex: cert_pin_sha256.map(|s| s.trim().to_ascii_lowercase()),
    });

    let cfg = rustls::ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()
        .map_err(|e| SiemDeliveryError::Permanent(format!("TLS protocol error: {e}")))?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_no_client_auth();
    Ok(Arc::new(cfg))
}

/// Builds a `reqwest::Client` configured with `build_siem_tls_config` and a strict timeout.
pub fn build_siem_http_client(
    cert_pin_sha256: Option<&str>,
    timeout: std::time::Duration,
) -> Result<reqwest::Client, SiemDeliveryError> {
    let tls_cfg = build_siem_tls_config(cert_pin_sha256)?;
    reqwest::Client::builder()
        .use_preconfigured_tls((*tls_cfg).clone())
        .timeout(timeout)
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .map_err(|e| SiemDeliveryError::Permanent(format!("Could not build SIEM HTTP client: {e}")))
}

/// Validates that an outbound SIEM endpoint URL uses `https://` and has a host.
pub fn parse_https_siem_url(endpoint: &str) -> Result<url::Url, SiemDeliveryError> {
    let parsed = url::Url::parse(endpoint)
        .map_err(|e| SiemDeliveryError::Permanent(format!("Invalid SIEM endpoint URL: {e}")))?;
    if parsed.scheme() != "https" || parsed.host_str().is_none() {
        return Err(SiemDeliveryError::Permanent(
            "SIEM HTTP/S3 endpoints must use https:// with a valid host.".into(),
        ));
    }
    Ok(parsed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn backoff_scales_exponentially_and_caps() {
        assert_eq!(compute_siem_backoff_secs(0), 0);
        assert_eq!(compute_siem_backoff_secs(1), 15);
        assert_eq!(compute_siem_backoff_secs(2), 30);
        assert_eq!(compute_siem_backoff_secs(3), 60);
        assert_eq!(compute_siem_backoff_secs(20), SIEM_BACKOFF_MAX_SECS);
    }

    #[test]
    fn parse_https_siem_url_rejects_plaintext_http() {
        assert!(parse_https_siem_url("http://siem.example.com/ingest").is_err());
        assert!(parse_https_siem_url("https://siem.example.com/ingest").is_ok());
    }
}
