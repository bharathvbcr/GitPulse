//! Shared `rustls` (`ring` provider) PKI, mTLS, and HTTP CONNECT proxy transport
//! layer governed by verified enterprise [`crate::remote::config::OrgPolicyBundle`] policy.
//!
//! Keeps TLS strictly on `rustls` with the `ring` provider (no `native-tls`)
//! while enforcing custom CA trust anchors, mandatory device-local mTLS, and
//! corporate HTTP CONNECT proxies with zero silent downgrades.

use base64::Engine as _;
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, PrivateKeyDer};
use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use url::Url;
use zeroize::Zeroizing;

/// Local-only env var pointing to the device's mTLS client certificate chain PEM.
pub const WAYLODE_MTLS_CERT_PATH_ENV: &str = "WAYLODE_MTLS_CERT_PATH";

/// Local-only env var pointing to the device's mTLS client private key PEM.
pub const WAYLODE_MTLS_KEY_PATH_ENV: &str = "WAYLODE_MTLS_KEY_PATH";

/// Default per-device client certificate filename inside the config directory.
pub const MTLS_CLIENT_CERT_FILE: &str = "mtls-client.crt";

/// Default per-device client private key filename inside the config directory.
pub const MTLS_CLIENT_KEY_FILE: &str = "mtls-client.key";

const MAX_PEM_FILE_BYTES: u64 = 256 * 1024;
const MAX_PROXY_HEADER_BYTES: usize = 16 * 1024;
const PROXY_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Verified transport policy extracted from an [`crate::remote::config::OrgPolicyBundle`].
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelayTransportPolicy {
    /// Optional custom enterprise CA bundle in PEM format.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ca_bundle_pem: Option<String>,
    /// When `true`, every relay transport must present a local device mTLS client
    /// certificate and fail closed if none is provisioned locally.
    #[serde(default)]
    pub require_mtls: bool,
    /// Optional corporate HTTP/HTTPS CONNECT proxy URL.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proxy_url: Option<String>,
    /// When `true`, the relay URL is locked to the signed policy bundle and
    /// cannot be overridden by local config or environment variables.
    #[serde(default)]
    pub lock_relay_url: bool,
}

/// Strictly device-local mTLS client identity (certificate chain + private key).
///
/// Client private keys MUST remain local to each device and are NEVER embedded
/// inside a shared signed [`crate::remote::config::OrgPolicyBundle`].
#[derive(Clone)]
pub struct LocalMtlsIdentity {
    pub cert_chain_pem: String,
    pub private_key_pem: Zeroizing<String>,
}

impl std::fmt::Debug for LocalMtlsIdentity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LocalMtlsIdentity")
            .field("cert_chain_pem_len", &self.cert_chain_pem.len())
            .field("private_key_pem", &"<redacted>")
            .finish()
    }
}

impl LocalMtlsIdentity {
    /// Constructs a local mTLS identity directly from PEM strings (primarily for tests).
    pub fn from_pem(cert_chain_pem: impl Into<String>, private_key_pem: impl Into<String>) -> Self {
        Self {
            cert_chain_pem: cert_chain_pem.into(),
            private_key_pem: Zeroizing::new(private_key_pem.into()),
        }
    }

    /// Loads a local mTLS certificate chain and private key from regular non-symlink
    /// files on disk, verifying private permissions on the key file on Unix.
    pub fn load_from_paths(cert_path: &Path, key_path: &Path) -> Result<Self, String> {
        let cert_chain_pem = read_pem_file_safe(cert_path, false)?;
        let private_key_pem = Zeroizing::new(read_pem_file_safe(key_path, true)?);
        let identity = Self {
            cert_chain_pem,
            private_key_pem,
        };
        let _ = parse_client_identity(&identity)?;
        Ok(identity)
    }

    /// Discovers a device-local mTLS identity from explicit env vars
    /// (`WAYLODE_MTLS_CERT_PATH` + `WAYLODE_MTLS_KEY_PATH`) or from
    /// `<config_dir>/mtls-client.crt` + `<config_dir>/mtls-client.key`.
    pub fn discover(config_dir: Option<&Path>) -> Result<Option<Self>, String> {
        let env_cert = std::env::var(WAYLODE_MTLS_CERT_PATH_ENV)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        let env_key = std::env::var(WAYLODE_MTLS_KEY_PATH_ENV)
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty());
        match (env_cert, env_key) {
            (Some(cert), Some(key)) => {
                return Self::load_from_paths(Path::new(&cert), Path::new(&key)).map(Some);
            }
            (Some(_), None) | (None, Some(_)) => {
                return Err(format!(
                    "both {WAYLODE_MTLS_CERT_PATH_ENV} and {WAYLODE_MTLS_KEY_PATH_ENV} must be set together"
                ));
            }
            (None, None) => {}
        }

        let dir_owned: Option<PathBuf> = match config_dir {
            Some(d) => Some(d.to_path_buf()),
            None => crate::tool_config::default_config_dir(),
        };
        if let Some(dir) = dir_owned {
            let cert_path = dir.join(MTLS_CLIENT_CERT_FILE);
            let key_path = dir.join(MTLS_CLIENT_KEY_FILE);
            let cert_exists = std::fs::symlink_metadata(&cert_path).is_ok();
            let key_exists = std::fs::symlink_metadata(&key_path).is_ok();
            match (cert_exists, key_exists) {
                (true, true) => return Self::load_from_paths(&cert_path, &key_path).map(Some),
                (true, false) | (false, true) => {
                    return Err(format!(
                        "incomplete local mTLS identity in {}: both {} and {} are required",
                        dir.display(),
                        MTLS_CLIENT_CERT_FILE,
                        MTLS_CLIENT_KEY_FILE
                    ));
                }
                (false, false) => {}
            }
        }
        Ok(None)
    }
}

fn read_pem_file_safe(path: &Path, require_private_mode: bool) -> Result<String, String> {
    use std::io::Read as _;
    let meta = std::fs::symlink_metadata(path)
        .map_err(|e| format!("failed to stat mTLS file {}: {e}", path.display()))?;
    if meta.file_type().is_symlink() || !meta.file_type().is_file() {
        return Err(format!(
            "refusing symlink or non-regular mTLS file {}",
            path.display()
        ));
    }
    if meta.len() > MAX_PEM_FILE_BYTES {
        return Err(format!(
            "mTLS file {} exceeds {} byte cap",
            path.display(),
            MAX_PEM_FILE_BYTES
        ));
    }
    #[cfg(unix)]
    if require_private_mode {
        use std::os::unix::fs::MetadataExt;
        if (meta.mode() & 0o077) != 0 {
            return Err(format!(
                "refusing mTLS private key {} with group/world permissions (mode {:o}); require 0600",
                path.display(),
                meta.mode() & 0o777
            ));
        }
    }
    #[cfg(not(unix))]
    let _ = require_private_mode;

    let mut opts = std::fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NOFOLLOW);
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("failed to open mTLS file {}: {e}", path.display()))?;
    let mut buf = String::new();
    file.take(MAX_PEM_FILE_BYTES + 1)
        .read_to_string(&mut buf)
        .map_err(|e| format!("failed to read mTLS file {}: {e}", path.display()))?;
    if buf.len() as u64 > MAX_PEM_FILE_BYTES {
        return Err(format!(
            "mTLS file {} exceeds {} byte cap",
            path.display(),
            MAX_PEM_FILE_BYTES
        ));
    }
    Ok(buf)
}

/// Returns `true` if `pem` contains any PEM private key block header.
pub fn contains_private_key_pem(pem: &str) -> bool {
    pem.lines().any(|line| {
        let trimmed = line.trim();
        trimmed.starts_with("-----BEGIN ")
            && trimmed.ends_with("-----")
            && trimmed.contains("PRIVATE KEY")
    })
}

/// Parses and validates a PEM-encoded CA certificate bundle.
///
/// Refuses embedded private keys (guardrail: client mTLS private keys must stay
/// local to each device and never appear in an [`crate::remote::config::OrgPolicyBundle`]).
pub fn parse_ca_bundle_pem(pem: &str) -> Result<Vec<CertificateDer<'static>>, String> {
    if contains_private_key_pem(pem) {
        return Err(
            "ca_bundle_pem must contain only CA certificates and must never embed private keys"
                .into(),
        );
    }
    let mut certs = Vec::new();
    for item in CertificateDer::pem_slice_iter(pem.as_bytes()) {
        let cert = item.map_err(|e| format!("invalid PEM certificate in ca_bundle_pem: {e}"))?;
        certs.push(cert);
    }
    if certs.is_empty() {
        return Err("ca_bundle_pem contains no valid X.509 PEM certificates".into());
    }
    Ok(certs)
}

/// Validates an enterprise proxy URL (`http://` or `https://` with host, no query/fragment).
pub fn validate_proxy_url(raw: &str) -> Result<Url, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("proxy_url must not be empty".into());
    }
    let parsed = Url::parse(trimmed).map_err(|e| format!("invalid proxy_url: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "proxy_url must use http:// or https:// (got {}://)",
            parsed.scheme()
        ));
    }
    if parsed.host_str().is_none() {
        return Err("proxy_url must include a host".into());
    }
    if parsed.query().is_some() || parsed.fragment().is_some() {
        return Err("proxy_url must not carry a query or fragment".into());
    }
    Ok(parsed)
}

fn parse_client_identity(
    identity: &LocalMtlsIdentity,
) -> Result<(Vec<CertificateDer<'static>>, PrivateKeyDer<'static>), String> {
    let mut cert_chain = Vec::new();
    for item in CertificateDer::pem_slice_iter(identity.cert_chain_pem.as_bytes()) {
        let cert = item.map_err(|e| format!("invalid mTLS client certificate PEM: {e}"))?;
        cert_chain.push(cert);
    }
    if cert_chain.is_empty() {
        return Err("mTLS client certificate PEM contains no certificates".into());
    }
    let key = PrivateKeyDer::from_pem_slice(identity.private_key_pem.as_bytes())
        .map_err(|e| format!("invalid mTLS client private key PEM: {e}"))?;
    Ok((cert_chain, key))
}

/// Builds a `rustls::ClientConfig` pinned to the `ring` provider, combining OS
/// root certificates with any verified `ca_bundle_pem` and optional/required
/// device-local mTLS client identity.
pub fn build_rustls_client_config(
    policy: &RelayTransportPolicy,
    mtls_identity: Option<&LocalMtlsIdentity>,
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
    build_rustls_client_config_from_roots(
        loaded.certs,
        &format!("{:?}", loaded.errors),
        policy,
        mtls_identity,
    )
}

/// Split from OS root loading so empty-root, custom-CA, and mTLS failure modes
/// are unit-testable on every host.
pub(crate) fn build_rustls_client_config_from_roots(
    os_certs: Vec<CertificateDer<'static>>,
    load_errors: &str,
    policy: &RelayTransportPolicy,
    mtls_identity: Option<&LocalMtlsIdentity>,
) -> Result<Arc<rustls::ClientConfig>, String> {
    let mut roots = rustls::RootCertStore::empty();
    let (os_added, _os_ignored) = roots.add_parsable_certificates(os_certs);

    let mut custom_added = 0usize;
    if let Some(ca_pem) = policy.ca_bundle_pem.as_deref() {
        let custom_certs = parse_ca_bundle_pem(ca_pem)?;
        let (added, _ignored) = roots.add_parsable_certificates(custom_certs);
        if added == 0 {
            return Err("enterprise ca_bundle_pem contained no usable X.509 trust anchors".into());
        }
        custom_added = added;
    }

    if os_added + custom_added == 0 {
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

    let config = if policy.require_mtls {
        let identity = mtls_identity.ok_or_else(|| {
            "enterprise policy requires mTLS client authentication, but no local client certificate/key was found"
                .to_string()
        })?;
        let (cert_chain, private_key) = parse_client_identity(identity)?;
        builder
            .with_client_auth_cert(cert_chain, private_key)
            .map_err(|e| format!("configure mTLS client auth: {e}"))?
    } else if let Some(identity) = mtls_identity {
        let (cert_chain, private_key) = parse_client_identity(identity)?;
        builder
            .with_client_auth_cert(cert_chain, private_key)
            .map_err(|e| format!("configure mTLS client auth: {e}"))?
    } else {
        builder.with_no_client_auth()
    };

    Ok(Arc::new(config))
}

/// Builds a `reqwest::Client` using the shared `rustls` (`ring`) TLS config and
/// verified enterprise proxy policy.
pub fn build_reqwest_client<F>(
    policy: &RelayTransportPolicy,
    mtls_identity: Option<&LocalMtlsIdentity>,
    timeout: Option<Duration>,
    connect_timeout: Option<Duration>,
    user_agent: Option<&str>,
    fallback_proxy: Option<F>,
) -> Result<reqwest::Client, String>
where
    F: FnOnce(reqwest::ClientBuilder) -> Result<reqwest::ClientBuilder, String>,
{
    let tls = build_rustls_client_config(policy, mtls_identity)?;
    let mut builder = reqwest::Client::builder()
        .use_preconfigured_tls(rustls::ClientConfig::clone(&tls))
        .redirect(reqwest::redirect::Policy::none());

    if let Some(t) = timeout {
        builder = builder.timeout(t);
    }
    if let Some(ct) = connect_timeout {
        builder = builder.connect_timeout(ct);
    }
    if let Some(ua) = user_agent {
        builder = builder.user_agent(ua);
    }

    if let Some(raw_proxy) = policy.proxy_url.as_deref() {
        let parsed = validate_proxy_url(raw_proxy)?;
        let proxy = reqwest::Proxy::all(parsed.as_str())
            .map_err(|e| format!("configure enterprise proxy: {e}"))?;
        builder = builder.proxy(proxy);
    } else if let Some(apply_fallback) = fallback_proxy {
        builder = apply_fallback(builder)?;
    } else {
        builder = builder.no_proxy();
    }

    builder
        .build()
        .map_err(|e| format!("build relay HTTP client: {e}"))
}

/// Opens a TCP tunnel to `target_host:target_port` via an HTTP `CONNECT` proxy.
pub async fn connect_http_proxy_tunnel(
    proxy_url: &str,
    target_host: &str,
    target_port: u16,
) -> Result<TcpStream, String> {
    let parsed = validate_proxy_url(proxy_url)?;
    let proxy_host = parsed
        .host_str()
        .ok_or_else(|| "proxy_url missing host".to_string())?;
    let proxy_port = parsed
        .port_or_known_default()
        .ok_or_else(|| "proxy_url missing port".to_string())?;

    let mut stream = tokio::time::timeout(
        PROXY_CONNECT_TIMEOUT,
        TcpStream::connect((proxy_host, proxy_port)),
    )
    .await
    .map_err(|_| format!("timed out connecting to HTTP proxy {proxy_host}:{proxy_port}"))?
    .map_err(|e| format!("failed connecting to HTTP proxy {proxy_host}:{proxy_port}: {e}"))?;

    let authority = if target_host.contains(':') && !target_host.starts_with('[') {
        format!("[{target_host}]:{target_port}")
    } else {
        format!("{target_host}:{target_port}")
    };

    let mut req = format!(
        "CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\nProxy-Connection: Keep-Alive\r\n"
    );
    if !parsed.username().is_empty() || parsed.password().is_some() {
        let user_pass = format!("{}:{}", parsed.username(), parsed.password().unwrap_or(""));
        let encoded = base64::engine::general_purpose::STANDARD.encode(user_pass.as_bytes());
        req.push_str(&format!("Proxy-Authorization: Basic {encoded}\r\n"));
    }
    req.push_str("\r\n");

    tokio::time::timeout(PROXY_CONNECT_TIMEOUT, stream.write_all(req.as_bytes()))
        .await
        .map_err(|_| "timed out writing HTTP CONNECT request to proxy".to_string())?
        .map_err(|e| format!("failed writing HTTP CONNECT request to proxy: {e}"))?;

    let mut header_buf = Vec::with_capacity(256);
    tokio::time::timeout(PROXY_CONNECT_TIMEOUT, async {
        let mut byte = [0u8; 1];
        loop {
            let n = stream
                .read(&mut byte)
                .await
                .map_err(|e| format!("failed reading HTTP CONNECT response: {e}"))?;
            if n == 0 {
                return Err("HTTP proxy closed connection during CONNECT handshake".to_string());
            }
            header_buf.push(byte[0]);
            if header_buf.ends_with(b"\r\n\r\n") {
                return Ok(());
            }
            if header_buf.len() >= MAX_PROXY_HEADER_BYTES {
                return Err("HTTP proxy CONNECT response headers exceeded 16 KiB limit".to_string());
            }
        }
    })
    .await
    .map_err(|_| "timed out waiting for HTTP CONNECT response from proxy".to_string())??;

    let response_text = String::from_utf8_lossy(&header_buf);
    let status_line = response_text.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .unwrap_or(0);
    if status_code != 200 {
        return Err(format!(
            "HTTP proxy refused CONNECT to {authority}: {}",
            status_line.trim()
        ));
    }

    Ok(stream)
}

/// Resolves the active [`RelayTransportPolicy`] and optional device-local
/// [`LocalMtlsIdentity`] from MDM-pinned enterprise policy (failing closed if an
/// MDM key is pinned without a valid, unexpired signed bundle).
pub fn active_relay_transport_policy(
    config_dir: Option<&Path>,
) -> Result<(RelayTransportPolicy, Option<LocalMtlsIdentity>), String> {
    let dir_owned = match config_dir {
        Some(d) => Some(d.to_path_buf()),
        None => crate::tool_config::default_config_dir(),
    };
    let resolution = crate::remote::config::resolve_managed_org_policy(
        dir_owned.as_deref(),
        crate::remote::tunnel::now_unix_secs(),
    );
    let policy = match resolution {
        crate::remote::config::ManagedOrgPolicyResolution::NotManaged => {
            RelayTransportPolicy::default()
        }
        crate::remote::config::ManagedOrgPolicyResolution::Verified(verified) => {
            verified.transport_policy
        }
        crate::remote::config::ManagedOrgPolicyResolution::MdmPinnedInvalid(err) => {
            return Err(err);
        }
    };
    let mtls_identity = if policy.require_mtls {
        LocalMtlsIdentity::discover(dir_owned.as_deref())?
    } else {
        None
    };
    Ok((policy, mtls_identity))
}
