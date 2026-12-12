//! Ephemeral per-session root CA for selective HTTPS MITM credential injection.
//!
//! Security invariants:
//! - The CA private key is generated in host memory (`ring` ECDSA P-256), wrapped
//!   in [`zeroize::Zeroizing`], rotated on every session, and NEVER written to disk.
//! - Only the public CA certificate PEM is materialized to a read-only temp file
//!   ([`EphemeralCaCertFile`]) for bind-mounting into Linux `bwrap` / OCI containers
//!   and exporting via `SSL_CERT_FILE`, `NODE_EXTRA_CA_CERTS`, and `REQUESTS_CA_BUNDLE`.
//! - Leaf certificates are minted in host memory on demand and cached per host for
//!   the lifetime of the session.

use base64::Engine as _;
use ring::rand::SystemRandom;
use ring::signature::{EcdsaKeyPair, KeyPair as _, ECDSA_P256_SHA256_ASN1_SIGNING};
use rustls::crypto::ring::sign::any_ecdsa_type;
use rustls::sign::CertifiedKey;
use rustls_pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use std::collections::HashMap;
use std::io::Write as _;
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use zeroize::Zeroizing;

static CA_FILE_SEQ: AtomicU64 = AtomicU64::new(1);

// OIDs in DER content bytes (without tag+length):
// 1.2.840.10045.4.3.2 (ecdsa-with-SHA256)
const OID_ECDSA_WITH_SHA256: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x04, 0x03, 0x02];
// 1.2.840.10045.2.1 (id-ecPublicKey)
const OID_EC_PUBLIC_KEY: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x02, 0x01];
// 1.2.840.10045.3.1.7 (prime256v1 / secp256r1)
const OID_PRIME256V1: &[u8] = &[0x2a, 0x86, 0x48, 0xce, 0x3d, 0x03, 0x01, 0x07];
// 2.5.4.3 (commonName)
const OID_COMMON_NAME: &[u8] = &[0x55, 0x04, 0x03];
// 2.5.29.15 (keyUsage)
const OID_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x0f];
// 2.5.29.17 (subjectAltName)
const OID_SUBJECT_ALT_NAME: &[u8] = &[0x55, 0x1d, 0x11];
// 2.5.29.19 (basicConstraints)
const OID_BASIC_CONSTRAINTS: &[u8] = &[0x55, 0x1d, 0x13];
// 2.5.29.37 (extKeyUsage)
const OID_EXT_KEY_USAGE: &[u8] = &[0x55, 0x1d, 0x25];
// 1.3.6.1.5.5.7.3.1 (id-kp-serverAuth)
const OID_SERVER_AUTH: &[u8] = &[0x2b, 0x06, 0x01, 0x05, 0x05, 0x07, 0x03, 0x01];

const CA_COMMON_NAME: &str = "Waylode Ephemeral Session CA";

/// Ephemeral per-session root CA whose private key lives exclusively in host memory.
pub struct EphemeralSessionCa {
    ca_pkcs8: Zeroizing<Vec<u8>>,
    ca_cert_der: Vec<u8>,
    ca_cert_pem: String,
    rng: SystemRandom,
    leaf_cache: Mutex<HashMap<String, Arc<CertifiedKey>>>,
}

impl std::fmt::Debug for EphemeralSessionCa {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EphemeralSessionCa")
            .field("ca_cert_der_len", &self.ca_cert_der.len())
            .finish_non_exhaustive()
    }
}

impl EphemeralSessionCa {
    /// Generates a fresh ECDSA P-256 root CA keypair and self-signed X.509v3 certificate in memory.
    pub fn generate() -> Result<Self, String> {
        let rng = SystemRandom::new();
        let pkcs8_doc = EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &rng)
            .map_err(|_| "failed to generate ephemeral CA keypair".to_owned())?;
        let ca_pkcs8 = Zeroizing::new(pkcs8_doc.as_ref().to_vec());
        let ca_keypair = EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &ca_pkcs8, &rng)
            .map_err(|_| "failed to load generated ephemeral CA keypair".to_owned())?;

        let now = SystemTime::now();
        let not_before = now.checked_sub(Duration::from_secs(300)).unwrap_or(now);
        let not_after = now + Duration::from_secs(24 * 3600);

        let ca_cert_der = build_x509_v3_cert(
            &ca_keypair,
            &rng,
            CA_COMMON_NAME,
            CA_COMMON_NAME,
            ca_keypair.public_key().as_ref(),
            not_before,
            not_after,
            true,
            None,
        )?;
        let ca_cert_pem = der_to_pem(&ca_cert_der);

        Ok(Self {
            ca_pkcs8,
            ca_cert_der,
            ca_cert_pem,
            rng,
            leaf_cache: Mutex::new(HashMap::new()),
        })
    }

    /// Returns the public CA certificate in DER format.
    pub fn ca_cert_der(&self) -> &[u8] {
        &self.ca_cert_der
    }

    /// Returns the public CA certificate in PEM format (safe to mount read-only into sandboxes).
    pub fn ca_cert_pem(&self) -> &str {
        &self.ca_cert_pem
    }

    /// Writes ONLY the public CA certificate PEM to a read-only ephemeral file for sandbox mounting.
    pub fn write_public_cert_file(&self, session_tag: &str) -> Result<EphemeralCaCertFile, String> {
        EphemeralCaCertFile::create(session_tag, &self.ca_cert_pem)
    }

    /// Mints (or returns a cached) X.509v3 leaf [`CertifiedKey`] for `host` signed by this session CA.
    pub fn certified_key_for_host(&self, host: &str) -> Result<Arc<CertifiedKey>, String> {
        let key_host = host
            .trim()
            .trim_start_matches('[')
            .trim_end_matches(']')
            .trim_end_matches('.')
            .to_ascii_lowercase();
        if key_host.is_empty() {
            return Err("cannot mint leaf certificate for empty host".to_owned());
        }
        if let Ok(cache) = self.leaf_cache.lock() {
            if let Some(existing) = cache.get(&key_host) {
                return Ok(Arc::clone(existing));
            }
        }

        let ca_keypair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &self.ca_pkcs8, &self.rng)
                .map_err(|_| "failed to load ephemeral CA keypair".to_owned())?;
        let leaf_pkcs8_doc =
            EcdsaKeyPair::generate_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &self.rng)
                .map_err(|_| "failed to generate ephemeral leaf keypair".to_owned())?;
        let leaf_pkcs8 = Zeroizing::new(leaf_pkcs8_doc.as_ref().to_vec());
        let leaf_keypair =
            EcdsaKeyPair::from_pkcs8(&ECDSA_P256_SHA256_ASN1_SIGNING, &leaf_pkcs8, &self.rng)
                .map_err(|_| "failed to load generated leaf keypair".to_owned())?;

        let now = SystemTime::now();
        let not_before = now.checked_sub(Duration::from_secs(300)).unwrap_or(now);
        let not_after = now + Duration::from_secs(24 * 3600);

        let leaf_der = build_x509_v3_cert(
            &ca_keypair,
            &self.rng,
            CA_COMMON_NAME,
            &key_host,
            leaf_keypair.public_key().as_ref(),
            not_before,
            not_after,
            false,
            Some(&key_host),
        )?;

        let priv_key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_pkcs8.to_vec()));
        let signing_key = any_ecdsa_type(&priv_key)
            .map_err(|e| format!("failed to build rustls signing key for leaf cert: {e}"))?;
        let certified = Arc::new(CertifiedKey::new(
            vec![
                CertificateDer::from(leaf_der),
                CertificateDer::from(self.ca_cert_der.clone()),
            ],
            signing_key,
        ));

        if let Ok(mut cache) = self.leaf_cache.lock() {
            if cache.len() >= 128 {
                cache.clear();
            }
            cache.insert(key_host, Arc::clone(&certified));
        }
        Ok(certified)
    }
}

/// RAII handle for the mounted public session CA PEM file (deleted automatically on [`Drop`]).
#[derive(Debug)]
pub struct EphemeralCaCertFile {
    pub path: PathBuf,
}

impl EphemeralCaCertFile {
    pub fn create(session_tag: &str, pem: &str) -> Result<Self, String> {
        if !pem.contains("BEGIN CERTIFICATE") || pem.contains("PRIVATE KEY") {
            return Err("refusing to write non-public CA certificate file".to_owned());
        }
        let clean: String = session_tag
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .take(24)
            .collect();
        let seq = CA_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "waylode-ca-{}-{}-{seq}.crt",
            if clean.is_empty() { "session" } else { &clean },
            std::process::id()
        ));

        let mut opts = std::fs::OpenOptions::new();
        opts.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            opts.mode(0o644);
        }
        let mut file = opts
            .open(&path)
            .map_err(|e| format!("failed to create ephemeral CA cert file: {e}"))?;
        if let Err(e) = file.write_all(pem.as_bytes()).and_then(|()| file.flush()) {
            let _ = std::fs::remove_file(&path);
            return Err(format!("failed to write ephemeral CA cert file: {e}"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o444));
        }
        Ok(Self { path })
    }
}

impl Drop for EphemeralCaCertFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

fn der_to_pem(der: &[u8]) -> String {
    let b64 = base64::engine::general_purpose::STANDARD.encode(der);
    let mut out = String::from("-----BEGIN CERTIFICATE-----\n");
    for chunk in b64.as_bytes().chunks(64) {
        if let Ok(line) = std::str::from_utf8(chunk) {
            out.push_str(line);
            out.push('\n');
        }
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

fn der_encode_length(len: usize, out: &mut Vec<u8>) {
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xff {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xffff {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xff) as u8);
    } else {
        out.push(0x83);
        out.push((len >> 16) as u8);
        out.push(((len >> 8) & 0xff) as u8);
        out.push((len & 0xff) as u8);
    }
}

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(1 + 4 + content.len());
    out.push(tag);
    der_encode_length(content.len(), &mut out);
    out.extend_from_slice(content);
    out
}

fn der_sequence(items: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = items.iter().map(Vec::len).sum();
    let mut content = Vec::with_capacity(total);
    for item in items {
        content.extend_from_slice(item);
    }
    der_tlv(0x30, &content)
}

fn der_set(items: &[Vec<u8>]) -> Vec<u8> {
    let total: usize = items.iter().map(Vec::len).sum();
    let mut content = Vec::with_capacity(total);
    for item in items {
        content.extend_from_slice(item);
    }
    der_tlv(0x31, &content)
}

fn der_oid(oid: &[u8]) -> Vec<u8> {
    der_tlv(0x06, oid)
}

fn der_integer_positive(bytes: &[u8]) -> Vec<u8> {
    let mut trimmed = bytes;
    while trimmed.len() > 1 && trimmed[0] == 0 {
        trimmed = &trimmed[1..];
    }
    let mut content = Vec::with_capacity(trimmed.len() + 1);
    if trimmed.is_empty() || (trimmed[0] & 0x80) != 0 {
        content.push(0x00);
    }
    content.extend_from_slice(trimmed);
    der_tlv(0x02, &content)
}

fn der_bit_string(bytes: &[u8], unused_bits: u8) -> Vec<u8> {
    let mut content = Vec::with_capacity(1 + bytes.len());
    content.push(unused_bits);
    content.extend_from_slice(bytes);
    der_tlv(0x03, &content)
}

fn der_octet_string(bytes: &[u8]) -> Vec<u8> {
    der_tlv(0x04, bytes)
}

fn der_utf8_string(s: &str) -> Vec<u8> {
    der_tlv(0x0c, s.as_bytes())
}

fn der_boolean(v: bool) -> Vec<u8> {
    der_tlv(0x01, &[if v { 0xff } else { 0x00 }])
}

fn der_name_cn(cn: &str) -> Vec<u8> {
    let atv = der_sequence(&[der_oid(OID_COMMON_NAME), der_utf8_string(cn)]);
    let rdn = der_set(&[atv]);
    der_sequence(&[rdn])
}

/// Formats a `SystemTime` as ASN.1 UTCTime (`YYMMDDHHMMSSZ`, valid for 1950..2049).
fn der_utc_time(t: SystemTime) -> Vec<u8> {
    let secs = t.duration_since(UNIX_EPOCH).unwrap_or_default().as_secs();
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;
    let (year, month, day) = civil_from_days(days);
    let yy = year.rem_euclid(100);
    let formatted = format!("{yy:02}{month:02}{day:02}{hour:02}{min:02}{sec:02}Z");
    der_tlv(0x17, formatted.as_bytes())
}

/// Howard Hinnant's civil-from-days algorithm (days since 1970-01-01).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    (year, m as u32, d as u32)
}

fn der_extension(oid: &[u8], critical: bool, value: &[u8]) -> Vec<u8> {
    let mut items = Vec::with_capacity(3);
    items.push(der_oid(oid));
    if critical {
        items.push(der_boolean(true));
    }
    items.push(der_octet_string(value));
    der_sequence(&items)
}

#[allow(clippy::too_many_arguments)]
fn build_x509_v3_cert(
    issuer_keypair: &EcdsaKeyPair,
    rng: &SystemRandom,
    issuer_cn: &str,
    subject_cn: &str,
    subject_pub_bytes: &[u8],
    not_before: SystemTime,
    not_after: SystemTime,
    is_ca: bool,
    san_host: Option<&str>,
) -> Result<Vec<u8>, String> {
    let mut serial = [0u8; 16];
    getrandom::fill(&mut serial)
        .map_err(|e| format!("failed to generate random cert serial: {e}"))?;
    serial[0] &= 0x7f;
    if serial.iter().all(|&b| b == 0) {
        serial[15] = 1;
    }

    let version_v3 = der_tlv(0xa0, &der_integer_positive(&[2]));
    let serial_der = der_integer_positive(&serial);
    let sig_alg = der_sequence(&[der_oid(OID_ECDSA_WITH_SHA256)]);
    let issuer = der_name_cn(issuer_cn);
    let validity = der_sequence(&[der_utc_time(not_before), der_utc_time(not_after)]);
    let subject = der_name_cn(subject_cn);

    let spki_alg = der_sequence(&[der_oid(OID_EC_PUBLIC_KEY), der_oid(OID_PRIME256V1)]);
    let spki = der_sequence(&[spki_alg, der_bit_string(subject_pub_bytes, 0)]);

    let mut exts = Vec::new();
    if is_ca {
        let bc_val = der_sequence(&[der_boolean(true), der_integer_positive(&[0])]);
        exts.push(der_extension(OID_BASIC_CONSTRAINTS, true, &bc_val));
        // keyCertSign (bit 5 -> 0x04) | cRLSign (bit 6 -> 0x02) = 0x06, 1 unused bit
        let ku_val = der_bit_string(&[0x06], 1);
        exts.push(der_extension(OID_KEY_USAGE, true, &ku_val));
    } else {
        let bc_val = der_sequence(&[]);
        exts.push(der_extension(OID_BASIC_CONSTRAINTS, true, &bc_val));
        // digitalSignature (bit 0 -> 0x80), 7 unused bits
        let ku_val = der_bit_string(&[0x80], 7);
        exts.push(der_extension(OID_KEY_USAGE, true, &ku_val));
        let eku_val = der_sequence(&[der_oid(OID_SERVER_AUTH)]);
        exts.push(der_extension(OID_EXT_KEY_USAGE, false, &eku_val));
        if let Some(host) = san_host {
            let general_name = match host.parse::<IpAddr>() {
                Ok(IpAddr::V4(v4)) => der_tlv(0x87, &v4.octets()),
                Ok(IpAddr::V6(v6)) => der_tlv(0x87, &v6.octets()),
                Err(_) => der_tlv(0x82, host.as_bytes()),
            };
            let san_val = der_sequence(&[general_name]);
            exts.push(der_extension(OID_SUBJECT_ALT_NAME, false, &san_val));
        }
    }
    let extensions_tagged = der_tlv(0xa3, &der_sequence(&exts));

    let tbs = der_sequence(&[
        version_v3,
        serial_der,
        sig_alg.clone(),
        issuer,
        validity,
        subject,
        spki,
        extensions_tagged,
    ]);

    let sig = issuer_keypair
        .sign(rng, &tbs)
        .map_err(|_| "failed to sign X.509 certificate".to_owned())?;

    Ok(der_sequence(&[
        tbs,
        sig_alg,
        der_bit_string(sig.as_ref(), 0),
    ]))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{ClientConfig, RootCertStore, ServerConfig};
    use rustls_pki_types::ServerName;

    #[test]
    fn generates_in_memory_ca_mints_valid_leaf_certs_and_writes_public_pem_only() {
        let ca = EphemeralSessionCa::generate().unwrap();
        assert!(ca.ca_cert_pem().contains("-----BEGIN CERTIFICATE-----"));
        assert!(!ca.ca_cert_pem().contains("PRIVATE KEY"));

        // Verify public cert file contains only public PEM and cleans up on drop.
        let file_path = {
            let cert_file = ca.write_public_cert_file("test-session").unwrap();
            let content = std::fs::read_to_string(&cert_file.path).unwrap();
            assert_eq!(content, ca.ca_cert_pem());
            assert!(!content.contains("PRIVATE KEY"));
            cert_file.path.clone()
        };
        assert!(!file_path.exists());

        // Verify leaf certificates for both DNS names and IP addresses pass a full rustls handshake.
        for host in ["api.anthropic.com", "127.0.0.1"] {
            let certified = ca.certified_key_for_host(host).unwrap();
            let provider = Arc::new(rustls::crypto::ring::default_provider());
            let mut roots = RootCertStore::empty();
            roots
                .add(CertificateDer::from(ca.ca_cert_der().to_vec()))
                .unwrap();

            let client_cfg = Arc::new(
                ClientConfig::builder_with_provider(Arc::clone(&provider))
                    .with_safe_default_protocol_versions()
                    .unwrap()
                    .with_root_certificates(roots)
                    .with_no_client_auth(),
            );
            let server_cfg = Arc::new(
                ServerConfig::builder_with_provider(provider)
                    .with_safe_default_protocol_versions()
                    .unwrap()
                    .with_no_client_auth()
                    .with_cert_resolver(Arc::new(SingleCertResolver(certified))),
            );

            let server_name = ServerName::try_from(host.to_owned()).unwrap();
            let mut client = rustls::ClientConnection::new(client_cfg, server_name).unwrap();
            let mut server = rustls::ServerConnection::new(server_cfg).unwrap();

            let mut c2s = Vec::new();
            let mut s2c = Vec::new();
            for _ in 0..8 {
                if !client.is_handshaking() && !server.is_handshaking() {
                    break;
                }
                c2s.clear();
                client.write_tls(&mut c2s).unwrap();
                if !c2s.is_empty() {
                    server.read_tls(&mut c2s.as_slice()).unwrap();
                    server.process_new_packets().unwrap();
                }
                s2c.clear();
                server.write_tls(&mut s2c).unwrap();
                if !s2c.is_empty() {
                    client.read_tls(&mut s2c.as_slice()).unwrap();
                    client.process_new_packets().unwrap();
                }
            }
            assert!(
                !client.is_handshaking(),
                "client handshake failed for {host}"
            );
            assert!(
                !server.is_handshaking(),
                "server handshake failed for {host}"
            );
        }
    }

    #[derive(Debug)]
    struct SingleCertResolver(Arc<CertifiedKey>);

    impl rustls::server::ResolvesServerCert for SingleCertResolver {
        fn resolve(
            &self,
            _client_hello: rustls::server::ClientHello<'_>,
        ) -> Option<Arc<CertifiedKey>> {
            Some(Arc::clone(&self.0))
        }
    }
}
