//! Unified `rustls` (`ring` provider) TLS builder and corporate HTTP CONNECT
//! proxy resolver for all Waylode relay transports.
//!
//! # Security Invariants
//!
//! - Uses `rustls` with the explicit `ring` crypto provider (zero `native-tls`
//!   or OpenSSL in the dependency graph).
//! - Certificate verification is never disabled.
//! - Loads OS native root certificates and optionally appends a custom PEM CA
//!   bundle and/or PEM/PKCS#8 client certificate mTLS identity.
//! - Fails closed on unreadable, empty, or malformed CA bundles, client
//!   certificates, private keys, or managed policy files.
//! - Private key material and proxy credentials are zeroized in memory and
//!   never appear in logs, error strings, or telemetry.

use crate::remote::mdm::{load_managed_relay_policy, validate_proxy_url, ManagedRelayPolicy};
use base64::Engine as _;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use url::Url;
use zeroize::Zeroizing;

const MAX_PEM_FILE_BYTES: u64 = 2 * 1024 * 1024;
const MAX_CONNECT_RESPONSE_BYTES: usize = 8 * 1024;
const LOOPBACK_NO_PROXY: &str = "localhost,127.0.0.1,[::1],::1";

/// Optional custom CA bundle and mTLS client identity paths for relay TLS.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RelayTlsOptions {
    pub custom_ca_pem_path: Option<PathBuf>,
    pub client_cert_pem_path: Option<PathBuf>,
    pub client_key_pem_path: Option<PathBuf>,
}

impl RelayTlsOptions {
    /// Resolves TLS options with strict precedence:
    /// 1. Active root-owned MDM managed policy.
    /// 2. Optional environment variables (`WAYLODE_RELAY_CA_CERT` / `WAYLODE_CA_BUNDLE`,
    ///    `WAYLODE_RELAY_CLIENT_CERT`, `WAYLODE_RELAY_CLIENT_KEY`).
    pub fn resolve() -> Result<Self, String> {
        let managed = load_managed_relay_policy()?;
        Ok(Self::from_managed_and_env(managed.as_ref()))
    }

    pub(crate) fn from_managed_and_env(managed: Option<&ManagedRelayPolicy>) -> Self {
        let custom_ca_pem_path = managed
            .and_then(|p| p.custom_ca_pem_path.clone())
            .or_else(|| env_path("WAYLODE_RELAY_CA_CERT", "WAYLODE_CA_BUNDLE"));

        let (client_cert_pem_path, client_key_pem_path) = match managed {
            Some(p) if p.client_cert_pem_path.is_some() || p.client_key_pem_path.is_some() => (
                p.client_cert_pem_path.clone(),
                p.client_key_pem_path.clone(),
            ),
            _ => (
                env_path("WAYLODE_RELAY_CLIENT_CERT", "GITPULSE_RELAY_CLIENT_CERT"),
                env_path("WAYLODE_RELAY_CLIENT_KEY", "GITPULSE_RELAY_CLIENT_KEY"),
            ),
        };

        Self {
            custom_ca_pem_path,
            client_cert_pem_path,
            client_key_pem_path,
        }
    }
}

fn env_path(primary: &str, legacy: &str) -> Option<PathBuf> {
    crate::env_compat::var_compat(primary, legacy)
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .map(PathBuf::from)
}

/// Builds the unified `rustls::ClientConfig` (`ring` provider, OS native roots,
/// optional custom CA bundle, optional mTLS client certificate).
pub fn relay_tls_client_config() -> Result<Arc<rustls::ClientConfig>, String> {
    let options = RelayTlsOptions::resolve()?;
    relay_tls_client_config_with_options(&options)
}

/// Builds the unified `rustls::ClientConfig` using explicit [`RelayTlsOptions`].
pub fn relay_tls_client_config_with_options(
    options: &RelayTlsOptions,
) -> Result<Arc<rustls::ClientConfig>, String> {
    let loaded = rustls_native_certs::load_native_certs();
    if !loaded.errors.is_empty() {
        log::warn!(
            target: "wayloded",
            "relay tls: {} native root certificate load error(s): {:?}",
            loaded.errors.len(),
            loaded.errors
        );
    }
    relay_tls_config_from_roots_and_options(loaded.certs, &format!("{:?}", loaded.errors), options)
}

/// Builds the `rustls::ClientConfig` from a provided OS root set with no custom
/// CA or client auth (kept for unit tests of OS root fail-closed behavior).
#[cfg(test)]
pub(crate) fn relay_tls_config_from_roots(
    certs: Vec<CertificateDer<'static>>,
    load_errors: &str,
) -> Result<Arc<rustls::ClientConfig>, String> {
    relay_tls_config_from_roots_and_options(certs, load_errors, &RelayTlsOptions::default())
}

/// Builds the `rustls::ClientConfig` from a provided OS root set plus optional
/// custom CA PEM bundle and optional mTLS client certificate + key.
pub fn relay_tls_config_from_roots_and_options(
    os_certs: Vec<CertificateDer<'static>>,
    load_errors: &str,
    options: &RelayTlsOptions,
) -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    let (added, _ignored) = roots.add_parsable_certificates(os_certs);
    if added == 0 && options.custom_ca_pem_path.is_none() {
        return Err(format!(
            "no usable root certificates in the OS trust store (errors: {load_errors})"
        ));
    }

    if let Some(ca_path) = options.custom_ca_pem_path.as_deref() {
        let ca_certs = load_pem_certificates(ca_path, "custom CA bundle")?;
        for cert in ca_certs {
            roots.add(cert).map_err(|_| {
                format!(
                    "custom CA bundle '{}' contains an invalid X.509 certificate",
                    ca_path.display()
                )
            })?;
        }
    }

    if roots.is_empty() {
        return Err(format!(
            "no usable root certificates in the OS trust store (errors: {load_errors})"
        ));
    }

    let builder = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| format!("protocol versions: {e}"))?
    .with_root_certificates(roots);

    let config = match (
        options.client_cert_pem_path.as_deref(),
        options.client_key_pem_path.as_deref(),
    ) {
        (None, None) => builder.with_no_client_auth(),
        (Some(_), None) | (None, Some(_)) => {
            return Err(
                "mTLS requires both a client certificate path and a client private key path"
                    .to_string(),
            );
        }
        (Some(cert_path), Some(key_path)) => {
            let cert_chain = load_pem_certificates(cert_path, "client certificate")?;
            let private_key = load_pem_private_key(key_path)?;
            builder
                .with_client_auth_cert(cert_chain, private_key)
                .map_err(|_| {
                    format!(
                        "failed to configure mTLS client identity from '{}'",
                        cert_path.display()
                    )
                })?
        }
    };

    Ok(Arc::new(config))
}

fn read_pem_file_zeroized(path: &Path, label: &str) -> Result<Zeroizing<Vec<u8>>, String> {
    use std::io::Read as _;
    let meta = std::fs::symlink_metadata(path)
        .map_err(|_| format!("{label} '{}' could not be read", path.display()))?;
    if meta.file_type().is_symlink() {
        return Err(format!("refusing symlink {label} '{}'", path.display()));
    }
    if !meta.file_type().is_file() {
        return Err(format!(
            "{label} '{}' is not a regular file",
            path.display()
        ));
    }
    if meta.len() == 0 {
        return Err(format!("{label} '{}' is empty", path.display()));
    }
    if meta.len() > MAX_PEM_FILE_BYTES {
        return Err(format!(
            "{label} '{}' exceeds maximum allowed size",
            path.display()
        ));
    }
    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .map_err(|_| format!("{label} '{}' could not be opened", path.display()))?;
    let mut buf = Zeroizing::new(Vec::new());
    file.take(MAX_PEM_FILE_BYTES + 1)
        .read_to_end(&mut buf)
        .map_err(|_| format!("{label} '{}' could not be read", path.display()))?;
    if buf.is_empty() || buf.iter().all(|b| b.is_ascii_whitespace()) {
        return Err(format!("{label} '{}' is empty", path.display()));
    }
    if buf.len() as u64 > MAX_PEM_FILE_BYTES {
        return Err(format!(
            "{label} '{}' exceeds maximum allowed size",
            path.display()
        ));
    }
    Ok(buf)
}

fn load_pem_certificates(path: &Path, label: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    let bytes = read_pem_file_zeroized(path, label)?;
    let mut certs = Vec::new();
    for item in CertificateDer::pem_slice_iter(&bytes) {
        let cert = item.map_err(|_| {
            format!(
                "{label} '{}' contains malformed PEM certificate data",
                path.display()
            )
        })?;
        certs.push(cert);
    }
    if certs.is_empty() {
        return Err(format!(
            "{label} '{}' contains no PEM certificates",
            path.display()
        ));
    }
    Ok(certs)
}

fn load_pem_private_key(path: &Path) -> Result<PrivateKeyDer<'static>, String> {
    let bytes = read_pem_file_zeroized(path, "client private key")?;
    PrivateKeyDer::from_pem_slice(&bytes).map_err(|_| {
        format!(
            "client private key '{}' is not a valid PEM/PKCS#8 private key",
            path.display()
        )
    })
}

/// Resolved corporate proxy configuration for relay HTTP and WebSocket clients.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayProxyConfig {
    Direct,
    Explicit(Url),
    System,
}

/// Resolves the corporate proxy configuration with strict MDM precedence.
pub fn resolve_corporate_proxy() -> Result<RelayProxyConfig, String> {
    let managed = load_managed_relay_policy()?;
    resolve_corporate_proxy_with_policy(managed.as_ref())
}

pub(crate) fn resolve_corporate_proxy_with_policy(
    managed: Option<&ManagedRelayPolicy>,
) -> Result<RelayProxyConfig, String> {
    if let Some(policy) = managed {
        if let Some(ref explicit) = policy.https_proxy {
            let parsed = validate_proxy_url(explicit)?;
            return Ok(RelayProxyConfig::Explicit(parsed));
        }
        if let Some(use_sys) = policy.use_system_proxy {
            if !use_sys {
                return Ok(RelayProxyConfig::Direct);
            }
            return resolve_system_proxy_env();
        }
    }

    let explicit_proxy =
        crate::env_compat::var_compat("WAYLODE_HTTPS_PROXY", "GITPULSE_HTTPS_PROXY")
            .map(|raw| raw.trim().to_string())
            .filter(|raw| !raw.is_empty());
    if let Some(explicit) = explicit_proxy {
        let parsed = validate_proxy_url(&explicit)?;
        return Ok(RelayProxyConfig::Explicit(parsed));
    }

    if crate::env_compat::is_truthy_compat("WAYLODE_USE_SYSTEM_PROXY", "GITPULSE_USE_SYSTEM_PROXY")
    {
        return resolve_system_proxy_env();
    }

    Ok(RelayProxyConfig::Direct)
}

fn resolve_system_proxy_env() -> Result<RelayProxyConfig, String> {
    let env_proxy = ["HTTPS_PROXY", "https_proxy", "HTTP_PROXY", "http_proxy"]
        .into_iter()
        .find_map(|k| std::env::var(k).ok())
        .map(|raw| raw.trim().to_string())
        .filter(|raw| !raw.is_empty());
    if let Some(raw) = env_proxy {
        let parsed = validate_proxy_url(&raw)?;
        Ok(RelayProxyConfig::Explicit(parsed))
    } else {
        Ok(RelayProxyConfig::System)
    }
}

/// Applies the shared corporate proxy configuration to a `reqwest::ClientBuilder`.
pub fn configure_corporate_proxy(
    builder: reqwest::ClientBuilder,
) -> Result<reqwest::ClientBuilder, String> {
    match resolve_corporate_proxy()? {
        RelayProxyConfig::Direct => Ok(builder.no_proxy()),
        RelayProxyConfig::System => Ok(builder),
        RelayProxyConfig::Explicit(parsed) => {
            let no_proxy = reqwest::NoProxy::from_string(LOOPBACK_NO_PROXY);
            let proxy = reqwest::Proxy::all(parsed.as_str())
                .map_err(|_| "Could not configure proxy.".to_string())?
                .no_proxy(no_proxy);
            Ok(builder.proxy(proxy))
        }
    }
}

/// Returns a `reqwest::ClientBuilder` preconfigured with the shared `rustls`
/// (`ring` + OS roots + optional custom CA + optional mTLS) config and
/// corporate proxy resolver.
pub fn relay_reqwest_client_builder() -> Result<reqwest::ClientBuilder, String> {
    let tls = relay_tls_client_config()?;
    let builder =
        reqwest::Client::builder().use_preconfigured_tls(rustls::ClientConfig::clone(&tls));
    configure_corporate_proxy(builder)
}

fn is_loopback_host_str(host: &str) -> bool {
    let trimmed = host.trim().trim_start_matches('[').trim_end_matches(']');
    trimmed.eq_ignore_ascii_case("localhost") || trimmed == "127.0.0.1" || trimmed == "::1"
}

/// Resolves whether a WebSocket / HTTPS target URL should tunnel through an
/// HTTP CONNECT proxy. Returns `Ok(None)` for direct connections or loopback targets.
pub fn resolve_proxy_for_url(target_url: &str) -> Result<Option<Url>, String> {
    let parsed = Url::parse(target_url).map_err(|_| "invalid relay target URL".to_string())?;
    let Some(host) = parsed.host_str() else {
        return Err("relay target URL has no host".to_string());
    };
    if is_loopback_host_str(host) {
        return Ok(None);
    }
    match resolve_corporate_proxy()? {
        RelayProxyConfig::Explicit(proxy_url) => Ok(Some(proxy_url)),
        RelayProxyConfig::Direct | RelayProxyConfig::System => Ok(None),
    }
}

/// Opens a TCP tunnel to the target host/port of `target_url` via HTTP CONNECT
/// on `proxy_url`, returning the established `TcpStream` ready for TLS + WS.
pub async fn connect_tcp_via_http_proxy_for_url(
    proxy_url: &Url,
    target_url: &str,
    timeout: Duration,
) -> Result<TcpStream, String> {
    let parsed = Url::parse(target_url).map_err(|_| "invalid relay target URL".to_string())?;
    let host = parsed
        .host_str()
        .ok_or_else(|| "relay target URL has no host".to_string())?;
    let port = parsed
        .port_or_known_default()
        .ok_or_else(|| "relay target URL has no known port".to_string())?;
    connect_tcp_via_http_proxy(proxy_url, host, port, timeout).await
}

/// Opens a TCP tunnel to `target_host:target_port` via HTTP `CONNECT` through `proxy_url`.
pub async fn connect_tcp_via_http_proxy(
    proxy_url: &Url,
    target_host: &str,
    target_port: u16,
    timeout: Duration,
) -> Result<TcpStream, String> {
    let proxy_host = proxy_url
        .host_str()
        .ok_or_else(|| "proxy URL has no host".to_string())?;
    let proxy_port = proxy_url
        .port_or_known_default()
        .ok_or_else(|| "proxy URL has no port".to_string())?;

    let proxy_addr = if proxy_host.contains(':') && !proxy_host.starts_with('[') {
        format!("[{proxy_host}]:{proxy_port}")
    } else {
        format!("{proxy_host}:{proxy_port}")
    };

    let authority = if target_host.contains(':') && !target_host.starts_with('[') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };

    let mut request = Zeroizing::new(format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: Keep-Alive\r\n"
    ));
    if !proxy_url.username().is_empty() || proxy_url.password().is_some() {
        let user = proxy_url.username();
        let pass = proxy_url.password().unwrap_or("");
        let raw_creds = Zeroizing::new(format!("{user}:{pass}"));
        let encoded =
            Zeroizing::new(base64::engine::general_purpose::STANDARD.encode(raw_creds.as_bytes()));
        request.push_str("Proxy-Authorization: Basic ");
        request.push_str(&encoded);
        request.push_str("\r\n");
    }
    request.push_str("\r\n");

    tokio::time::timeout(timeout, async move {
        let mut stream = TcpStream::connect(&proxy_addr)
            .await
            .map_err(|_| "could not connect to HTTP proxy".to_string())?;
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|_| "failed to send HTTP CONNECT request to proxy".to_string())?;
        stream
            .flush()
            .await
            .map_err(|_| "failed to flush HTTP CONNECT request to proxy".to_string())?;

        let mut response = Vec::with_capacity(256);
        let mut byte = [0u8; 1];
        while !response.ends_with(b"\r\n\r\n") {
            if response.len() >= MAX_CONNECT_RESPONSE_BYTES {
                return Err("HTTP proxy CONNECT response header exceeded size limit".to_string());
            }
            let n = stream
                .read(&mut byte)
                .await
                .map_err(|_| "failed reading HTTP proxy CONNECT response".to_string())?;
            if n == 0 {
                return Err("HTTP proxy closed connection before completing CONNECT".to_string());
            }
            response.push(byte[0]);
        }

        let header_text = std::str::from_utf8(&response)
            .map_err(|_| "HTTP proxy returned non-UTF-8 CONNECT response".to_string())?;
        let status_line = header_text
            .lines()
            .next()
            .ok_or_else(|| "HTTP proxy returned empty CONNECT response".to_string())?;
        let mut parts = status_line.split_whitespace();
        let version = parts.next().unwrap_or("");
        let status_code = parts.next().unwrap_or("");
        if !(version.starts_with("HTTP/1.") && status_code == "200") {
            return Err(format!(
                "HTTP proxy rejected CONNECT tunnel with status {status_code}"
            ));
        }

        Ok(stream)
    })
    .await
    .map_err(|_| "timed out establishing HTTP CONNECT proxy tunnel".to_string())?
}
