//! Step 2/3: Tokio async HTTP/CONNECT domain-allowlist & credential-injecting egress proxy.
//!
//! Security invariants:
//! - Real API keys NEVER enter container or sandbox environments. Children receive
//!   opaque placeholders plus `HTTP_PROXY`/`HTTPS_PROXY` pointing at this loopback proxy.
//! - Bounded request header reading (capped BEFORE allocation at 64 KiB) + idle timeouts +
//!   concurrency semaphore (`MAX_CONCURRENT_PROXY_CONNS`) + optional per-session
//!   `Proxy-Authorization` secret validation.
//! - Outbound requests are evaluated against `EgressPolicy`:
//!   - `DenyAll`: blocks every target.
//!   - `Allowlist`: default-deny unless host matches an explicit domain/wildcard rule.
//!   - Unconditional resolved IP check (even if `deny_raw_ips` is unset) rejecting
//!     loopback, RFC1918, link-local, CGNAT, ULA, NAT64 (`64:ff9b::/96`), IPv4-compatible
//!     (`::a.b.c.d`), 6to4 (`2002::/16`), benchmark (`198.18.0.0/15`), IPv4-mapped
//!     (`::ffff:...`), and cloud metadata SSRF targets, dialing the validated IP directly.
//! - Credential injection in v1 is strictly bound to exact `http://` (plain HTTP /
//!   local reverse-proxy) origins: HTTPS `CONNECT` tunnels pass end-to-end encrypted
//!   without MITM header injection (so HTTPS provider auth inside containers requires
//!   a TLS reverse-proxy route or container-side login).
//! - Every decision is recorded in a bounded ring buffer (`EgressAuditLog`) with
//!   secrets redacted.

use crate::isolation::policy::{AwsSigV4Binding, EgressMode, EgressPolicy};
use base64::Engine as _;
use sha2::{Digest as _, Sha256};
use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Semaphore};
use url::Url;

pub const DEFAULT_AUDIT_CAPACITY: usize = 1024;
/// Path prefix for origin-bound local TLS reverse-proxy requests:
/// `http://<local-or-unix>/_waylode_tls/<host>[:<port>]/<path>`.
pub const REVERSE_PROXY_PREFIX: &str = "/_waylode_tls/";
const MAX_REQUEST_HEAD_BYTES: usize = 64 * 1024;
const MAX_SIGV4_BODY_BYTES: usize = 16 * 1024 * 1024;
const MAX_CONCURRENT_PROXY_CONNS: usize = 128;
const PROXY_HEAD_TIMEOUT: Duration = Duration::from_secs(15);
static UNIX_SOCKET_SEQ: AtomicU64 = AtomicU64::new(1);

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EgressDecision {
    Allowed,
    BlockedAllowlist,
    BlockedRawIp,
    BlockedMetadataSsrf,
    BlockedDenyAll,
    BlockedInvalidTarget,
    BlockedUnauthorized,
}

#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct EgressAuditEntry {
    pub timestamp_secs: u64,
    pub method: String,
    pub target_host: String,
    pub target_origin: String,
    pub decision: EgressDecision,
    pub credential_injected: bool,
    pub detail: String,
}

/// Bounded in-memory ring buffer of proxy egress audit records.
#[derive(Debug, Clone)]
pub struct EgressAuditLog {
    capacity: usize,
    entries: Arc<Mutex<VecDeque<EgressAuditEntry>>>,
}

impl Default for EgressAuditLog {
    fn default() -> Self {
        Self::new(DEFAULT_AUDIT_CAPACITY)
    }
}

impl EgressAuditLog {
    pub fn new(capacity: usize) -> Self {
        Self {
            capacity: capacity.max(16),
            entries: Arc::new(Mutex::new(VecDeque::with_capacity(capacity.max(16)))),
        }
    }

    pub fn record(&self, entry: EgressAuditEntry) {
        if let Ok(mut guard) = self.entries.lock() {
            if guard.len() >= self.capacity {
                guard.pop_front();
            }
            guard.push_back(entry);
        }
    }

    pub fn snapshot(&self, limit: usize) -> Vec<EgressAuditEntry> {
        let Ok(guard) = self.entries.lock() else {
            return Vec::new();
        };
        let take = limit.min(guard.len());
        guard.iter().rev().take(take).cloned().collect()
    }
}

/// Runtime secret values held ONLY on the host inside the proxy (never exported to children).
#[derive(Debug, Clone, Default)]
pub struct ProxySecretStore {
    /// Maps `CredentialBinding::env_var` -> real secret value.
    pub secrets_by_env: HashMap<String, String>,
}

/// Normalizes an origin URL to lowercase `scheme://host[:port]` (omitting default ports 80/443).
pub fn canonical_origin(raw: &str) -> Option<String> {
    let url = Url::parse(raw.trim()).ok()?;
    let scheme = url.scheme().to_ascii_lowercase();
    let host = url.host_str()?.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return None;
    }
    let port = url.port();
    let is_default_port = matches!(
        (scheme.as_str(), port),
        ("http", Some(80)) | ("https", Some(443)) | (_, None)
    );
    if is_default_port {
        Some(format!("{scheme}://{host}"))
    } else {
        Some(format!("{scheme}://{host}:{}", port.unwrap_or_default()))
    }
}

fn is_metadata_host(host_lower: &str) -> bool {
    let clean = host_lower.trim_end_matches('.');
    matches!(
        clean,
        "169.254.169.254"
            | "100.100.100.200"
            | "metadata.google.internal"
            | "metadata.goog"
            | "metadata.azure.internal"
            | "fd00:ec2::254"
            | "[fd00:ec2::254]"
    )
}

/// Detects IPv4, IPv6, bracketed IPv6, integer/hex/octal IP representations, and `localhost`.
pub fn is_raw_ip_or_local_host(host: &str) -> bool {
    let trimmed = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    if trimmed.is_empty() {
        return true;
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower == "localhost" || lower.ends_with(".localhost") || lower.ends_with(".local") {
        return true;
    }
    if trimmed.parse::<IpAddr>().is_ok() {
        return true;
    }
    if trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return true;
    }
    if let Some(hex) = lower.strip_prefix("0x") {
        if !hex.is_empty() && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return true;
        }
    }
    let parts: Vec<&str> = lower.split('.').collect();
    (2..=4).contains(&parts.len())
        && parts.iter().all(|p| {
            !p.is_empty()
                && (p.bytes().all(|b| b.is_ascii_digit())
                    || p.strip_prefix("0x")
                        .is_some_and(|h| !h.is_empty() && h.bytes().all(|b| b.is_ascii_hexdigit())))
        })
}

/// Matches a hostname against an allowlist pattern (`api.anthropic.com` or `*.github.com`),
/// stripping trailing DNS root dots on both sides.
pub fn domain_matches(host: &str, pattern: &str) -> bool {
    let host_l = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let pat_l = pattern.trim().trim_end_matches('.').to_ascii_lowercase();
    if pat_l.is_empty() || host_l.is_empty() {
        return false;
    }
    if pat_l == "*" {
        return true;
    }
    if let Some(suffix) = pat_l.strip_prefix("*.") {
        return host_l == suffix || host_l.ends_with(&format!(".{suffix}"));
    }
    host_l == pat_l
}

/// Returns true when a resolved IP address belongs to loopback, private RFC1918,
/// link-local (`169.254.0.0/16` / `fe80::/10`), CGNAT (`100.64.0.0/10`), benchmark
/// (`198.18.0.0/15`), ULA (`fc00::/7`), NAT64 (`64:ff9b::/96`), 6to4 (`2002::/16`),
/// IPv4-compatible (`::a.b.c.d`), IPv4-mapped (`::ffff:...`), unspecified (`0.0.0.0/8` / `::`),
/// or multicast ranges.
pub fn is_blocked_resolved_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_blocked_ipv4_octets(v4.octets()),
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_blocked_ipv4_octets(v4.octets());
            }
            if let Some(v4) = v6.to_ipv4() {
                return is_blocked_ipv4_octets(v4.octets());
            }
            let segs = v6.segments();
            // NAT64 well-known `64:ff9b::/96` & local-use `64:ff9b:1::/48`
            if segs[0] == 0x0064 && (segs[1] == 0xff9b || segs[1] == 0xff9b && segs[2] == 1) {
                let embedded = std::net::Ipv4Addr::new(
                    (segs[6] >> 8) as u8,
                    segs[6] as u8,
                    (segs[7] >> 8) as u8,
                    segs[7] as u8,
                );
                return is_blocked_ipv4_octets(embedded.octets()) || segs[0] == 0x0064;
            }
            // 6to4 (`2002::/16`): check embedded IPv4 in `segs[1..=2]` and block private/loopback
            if segs[0] == 0x2002 {
                let embedded = [
                    (segs[1] >> 8) as u8,
                    segs[1] as u8,
                    (segs[2] >> 8) as u8,
                    segs[2] as u8,
                ];
                if is_blocked_ipv4_octets(embedded) {
                    return true;
                }
                // Block 6to4 unconditionally to prevent IPv4-encapsulation SSRF bypasses.
                return true;
            }
            v6.is_unspecified()
                || v6.is_loopback()
                || v6.is_multicast()
                || (segs[0] & 0xfe00) == 0xfc00 // fc00::/7 ULA (incl. fd00:ec2::254)
                || (segs[0] & 0xffc0) == 0xfe80 // fe80::/10 link-local
        }
    }
}

const fn is_blocked_ipv4_octets(octets: [u8; 4]) -> bool {
    let [a, b, _, _] = octets;
    a == 0 // 0.0.0.0/8
        || a == 10 // 10.0.0.0/8
        || (a == 100 && (b & 0b1100_0000) == 64) // 100.64.0.0/10 (CGNAT / Alibaba metadata)
        || a == 127 // 127.0.0.0/8 loopback
        || (a == 169 && b == 254) // 169.254.0.0/16 link-local / cloud metadata
        || (a == 172 && b >= 16 && b <= 31) // 172.16.0.0/12
        || (a == 192 && b == 168) // 192.168.0.0/16
        || (a == 198 && (b == 18 || b == 19)) // 198.18.0.0/15 benchmarking
        || a >= 224 // 224.0.0.0/4 multicast + reserved
}

fn classify_blocked_ip(ip: IpAddr) -> EgressDecision {
    let s = ip.to_string();
    if s == "169.254.169.254"
        || s == "100.100.100.200"
        || s == "fd00:ec2::254"
        || matches!(ip, IpAddr::V4(v4) if v4.octets()[0] == 169 && v4.octets()[1] == 254)
    {
        EgressDecision::BlockedMetadataSsrf
    } else {
        EgressDecision::BlockedRawIp
    }
}

/// Resolves `(host, port)` on the host and validates ALL resolved IP addresses unconditionally
/// BEFORE dialing (preventing DNS-rebinding SSRF attacks).
pub(crate) async fn resolve_and_validate_addrs(
    host: &str,
    port: u16,
    allow_loopback_for_test: bool,
) -> Result<Vec<SocketAddr>, (EgressDecision, String)> {
    let host_trimmed = host.trim().trim_end_matches('.');
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host_trimmed, port))
        .await
        .map_err(|e| {
            (
                EgressDecision::BlockedInvalidTarget,
                format!("DNS resolution failed for {host_trimmed}: {e}"),
            )
        })?
        .collect();
    if addrs.is_empty() {
        return Err((
            EgressDecision::BlockedInvalidTarget,
            format!("DNS returned no addresses for {host_trimmed}"),
        ));
    }

    if !allow_loopback_for_test {
        for addr in &addrs {
            if is_blocked_resolved_ip(addr.ip()) {
                return Err((
                    classify_blocked_ip(addr.ip()),
                    format!(
                        "DNS rebinding / SSRF protection blocked resolved IP {} for host {host_trimmed}",
                        addr.ip()
                    ),
                ));
            }
        }
    }

    Ok(addrs)
}

/// Evaluates whether a target host is permitted under `policy`.
pub fn evaluate_egress_host(
    policy: &EgressPolicy,
    host: &str,
    allow_loopback_for_test: bool,
) -> EgressDecision {
    let host_clean = host
        .trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.');
    if host_clean.is_empty() {
        return EgressDecision::BlockedInvalidTarget;
    }
    let lower = host_clean.to_ascii_lowercase();
    if is_metadata_host(&lower) {
        return EgressDecision::BlockedMetadataSsrf;
    }

    if policy.mode == EgressMode::DenyAll {
        return EgressDecision::BlockedDenyAll;
    }

    let is_loopback_literal = lower == "127.0.0.1" || lower == "::1";
    if policy.deny_raw_ips
        && !(allow_loopback_for_test && is_loopback_literal)
        && is_raw_ip_or_local_host(host_clean)
    {
        return EgressDecision::BlockedRawIp;
    }

    match policy.mode {
        EgressMode::Open => EgressDecision::Allowed,
        EgressMode::Allowlist => {
            if policy
                .allowed_domains
                .iter()
                .any(|pat| domain_matches(&lower, pat))
            {
                EgressDecision::Allowed
            } else {
                EgressDecision::BlockedAllowlist
            }
        }
        EgressMode::DenyAll => EgressDecision::BlockedDenyAll,
    }
}

/// Finds matching [`CredentialBinding`] entries whose `allowed_origins` exactly contain `origin`.
///
/// Only injects on `http://` origins (plain HTTP reverse-proxy / local endpoint), never on
/// plaintext port-443 upgrades.
pub fn matching_credential_headers<'a>(
    policy: &'a EgressPolicy,
    secrets: &'a ProxySecretStore,
    origin: &str,
) -> Vec<(String, String)> {
    let Some(norm_origin) = canonical_origin(origin) else {
        return Vec::new();
    };
    if !norm_origin.starts_with("http://") {
        return Vec::new();
    }
    let mut headers = Vec::new();
    for binding in &policy.credential_bindings {
        let origin_allowed = binding
            .allowed_origins
            .iter()
            .filter_map(|o| canonical_origin(o))
            .any(|o| o == norm_origin);
        if !origin_allowed {
            continue;
        }
        if let Some(secret) = secrets.secrets_by_env.get(&binding.env_var) {
            if !secret.is_empty() {
                let value = match &binding.header_prefix {
                    Some(prefix) => format!("{prefix}{secret}"),
                    None => secret.clone(),
                };
                headers.push((binding.header_name.clone(), value));
            }
        }
    }
    headers
}

/// Finds matching [`CredentialBinding`] entries whose `allowed_origins` exactly contain `origin`
/// for verified `https://` reverse-proxy upstreams.
///
/// Only called by the host's origin-bound TLS reverse-proxy handler after validating the
/// target host against `EgressPolicy`, verifying all resolved IPs against SSRF rules, and
/// upgrading the upstream connection to verified TLS.
pub fn matching_tls_credential_headers<'a>(
    policy: &'a EgressPolicy,
    secrets: &'a ProxySecretStore,
    origin: &str,
) -> Vec<(String, String)> {
    let Some(norm_origin) = canonical_origin(origin) else {
        return Vec::new();
    };
    if !norm_origin.starts_with("https://") {
        return Vec::new();
    }
    let mut headers = Vec::new();
    for binding in &policy.credential_bindings {
        let origin_allowed = binding
            .allowed_origins
            .iter()
            .filter_map(|o| canonical_origin(o))
            .any(|o| o == norm_origin);
        if !origin_allowed {
            continue;
        }
        if let Some(secret) = secrets.secrets_by_env.get(&binding.env_var) {
            if !secret.is_empty() {
                let value = match &binding.header_prefix {
                    Some(prefix) => format!("{prefix}{secret}"),
                    None => secret.clone(),
                };
                headers.push((binding.header_name.clone(), value));
            }
        }
    }
    headers
}

/// Finds the first [`AwsSigV4Binding`] whose `allowed_origins` exactly contain `origin` (`https://...`).
pub fn matching_aws_sigv4_binding<'a>(
    policy: &'a EgressPolicy,
    origin: &str,
) -> Option<&'a AwsSigV4Binding> {
    let norm_origin = canonical_origin(origin)?;
    if !norm_origin.starts_with("https://") {
        return None;
    }
    policy.aws_sigv4_bindings.iter().find(|binding| {
        binding
            .allowed_origins
            .iter()
            .filter_map(|o| canonical_origin(o))
            .any(|o| o == norm_origin)
    })
}

/// Pure-Rust RFC 2104 HMAC-SHA256 using `sha2::Sha256` (zero extra crate dependencies).
fn hmac_sha256(key: &[u8], msg: &[u8]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut k_block = [0u8; BLOCK_SIZE];
    if key.len() > BLOCK_SIZE {
        let hashed = Sha256::digest(key);
        k_block[..32].copy_from_slice(&hashed);
    } else {
        k_block[..key.len()].copy_from_slice(key);
    }
    let mut ipad = [0x36u8; BLOCK_SIZE];
    let mut opad = [0x5cu8; BLOCK_SIZE];
    for i in 0..BLOCK_SIZE {
        ipad[i] ^= k_block[i];
        opad[i] ^= k_block[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(msg);
    let inner_digest = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_digest);
    let out = outer.finalize();
    let mut arr = [0u8; 32];
    arr.copy_from_slice(&out);
    arr
}

fn hex_lower(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

fn sha256_hex(data: &[u8]) -> String {
    hex_lower(&Sha256::digest(data))
}

/// Formats a UTC `SystemTime` as `(amz_date: YYYYMMDDTHHMMSSZ, date_stamp: YYYYMMDD)`.
fn format_amz_utc_timestamp(now: SystemTime) -> (String, String) {
    let secs = now
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    // Howard Hinnant civil_from_days algorithm (no chrono dependency needed).
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let hour = rem / 3600;
    let min = (rem % 3600) / 60;
    let sec = rem % 60;

    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = y + i64::from(m <= 2);

    let date_stamp = format!("{year:04}{m:02}{d:02}");
    let amz_date = format!("{date_stamp}T{hour:02}{min:02}{sec:02}Z");
    (amz_date, date_stamp)
}

/// Computes AWS SigV4 authorization headers (`x-amz-date`, `x-amz-content-sha256`,
/// optional `x-amz-security-token`, and `authorization`) entirely on the host.
pub(crate) fn compute_aws_sigv4_headers(
    method: &str,
    canonical_uri: &str,
    canonical_query: &str,
    host_header: &str,
    payload: &[u8],
    binding: &AwsSigV4Binding,
    secrets: &ProxySecretStore,
    amz_date: &str,
    date_stamp: &str,
) -> Option<Vec<(String, String)>> {
    let access_key = secrets
        .secrets_by_env
        .get(&binding.access_key_env)
        .filter(|s| !s.is_empty())?;
    let secret_key = secrets
        .secrets_by_env
        .get(&binding.secret_key_env)
        .filter(|s| !s.is_empty())?;
    let session_token = binding
        .session_token_env
        .as_deref()
        .and_then(|env_var| secrets.secrets_by_env.get(env_var))
        .filter(|s| !s.is_empty());

    let payload_hash = sha256_hex(payload);

    let mut signed = BTreeMap::<String, String>::new();
    signed.insert("host".to_owned(), host_header.trim().to_ascii_lowercase());
    signed.insert("x-amz-content-sha256".to_owned(), payload_hash.clone());
    signed.insert("x-amz-date".to_owned(), amz_date.to_owned());
    if let Some(tok) = session_token {
        signed.insert("x-amz-security-token".to_owned(), tok.trim().to_owned());
    }

    let mut canonical_headers = String::new();
    let mut signed_header_names = Vec::with_capacity(signed.len());
    for (k, v) in &signed {
        canonical_headers.push_str(k);
        canonical_headers.push(':');
        canonical_headers.push_str(v);
        canonical_headers.push('\n');
        signed_header_names.push(k.as_str());
    }
    let signed_headers_str = signed_header_names.join(";");

    let uri = if canonical_uri.is_empty() {
        "/"
    } else {
        canonical_uri
    };
    let canonical_request = format!(
        "{}\n{}\n{}\n{}\n{}\n{}",
        method.to_ascii_uppercase(),
        uri,
        canonical_query,
        canonical_headers,
        signed_headers_str,
        payload_hash
    );

    let credential_scope = format!(
        "{date_stamp}/{}/{}/aws4_request",
        binding.region, binding.service
    );
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{credential_scope}\n{}",
        sha256_hex(canonical_request.as_bytes())
    );

    let k_date = hmac_sha256(
        format!("AWS4{secret_key}").as_bytes(),
        date_stamp.as_bytes(),
    );
    let k_region = hmac_sha256(&k_date, binding.region.as_bytes());
    let k_service = hmac_sha256(&k_region, binding.service.as_bytes());
    let k_signing = hmac_sha256(&k_service, b"aws4_request");
    let signature = hex_lower(&hmac_sha256(&k_signing, string_to_sign.as_bytes()));

    let authorization = format!(
        "AWS4-HMAC-SHA256 Credential={access_key}/{credential_scope}, SignedHeaders={signed_headers_str}, Signature={signature}"
    );

    let mut out = vec![
        ("x-amz-date".to_owned(), amz_date.to_owned()),
        ("x-amz-content-sha256".to_owned(), payload_hash),
    ];
    if let Some(tok) = session_token {
        out.push(("x-amz-security-token".to_owned(), tok.clone()));
    }
    out.push(("authorization".to_owned(), authorization));
    Some(out)
}

/// Builds a sanitized child environment map:
/// - Strips every real secret named in `policy.credential_bindings` and `policy.aws_sigv4_bindings`
///   (replacing with opaque placeholders).
/// - Injects `HTTP_PROXY` / `HTTPS_PROXY` / `ALL_PROXY` pointing to `proxy_url`.
pub fn sanitized_child_env(
    base_env: &[(String, String)],
    policy: &EgressPolicy,
    proxy_url: &str,
) -> HashMap<String, String> {
    let mut out: HashMap<String, String> = base_env.iter().cloned().collect();
    for binding in &policy.credential_bindings {
        out.insert(
            binding.env_var.clone(),
            format!("waylode-proxy-placeholder:{}", binding.env_var),
        );
    }
    for sigv4 in &policy.aws_sigv4_bindings {
        out.insert(
            sigv4.access_key_env.clone(),
            format!("waylode-proxy-placeholder:{}", sigv4.access_key_env),
        );
        out.insert(
            sigv4.secret_key_env.clone(),
            format!("waylode-proxy-placeholder:{}", sigv4.secret_key_env),
        );
        if let Some(ref tok_env) = sigv4.session_token_env {
            out.insert(
                tok_env.clone(),
                format!("waylode-proxy-placeholder:{tok_env}"),
            );
        }
    }
    if !proxy_url.is_empty() {
        for key in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            out.insert(key.to_owned(), proxy_url.to_owned());
        }
    }
    out
}

/// Running Tokio loopback or Unix-socket egress proxy handle.
/// Shuts down cleanly and removes any session Unix socket directory on [`EgressProxyHandle::shutdown`] or drop.
pub struct EgressProxyHandle {
    pub addr: SocketAddr,
    pub socket_path: Option<PathBuf>,
    pub audit: EgressAuditLog,
    shutdown_tx: Option<oneshot::Sender<()>>,
    cleanup_dir: Option<PathBuf>,
}

impl EgressProxyHandle {
    pub fn proxy_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        self.cleanup_socket_dir();
    }

    fn cleanup_socket_dir(&mut self) {
        if let Some(sock) = self.socket_path.as_ref() {
            let _ = std::fs::remove_file(sock);
        }
        if let Some(dir) = self.cleanup_dir.take() {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

impl Drop for EgressProxyHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        self.cleanup_socket_dir();
    }
}

enum ProxyListener {
    Tcp(TcpListener),
    #[cfg(unix)]
    Unix(tokio::net::UnixListener),
}

/// The accept loop of a bound proxy, returned beside its handle. It runs only
/// while its owner drives [`EgressProxyServer::serve`], so no task is left
/// detached on a runtime: a panic in the loop reaches the owner's thread, and
/// the loop joins every connection it starts and logs one that panicked.
pub struct EgressProxyServer {
    listener: ProxyListener,
    policy: Arc<EgressPolicy>,
    secrets: Arc<ProxySecretStore>,
    audit: EgressAuditLog,
    auth_token: Option<Arc<String>>,
    semaphore: Arc<Semaphore>,
    shutdown_rx: oneshot::Receiver<()>,
    allow_loopback_for_test: bool,
    tls_config_override: Option<Arc<rustls::ClientConfig>>,
}

impl EgressProxyServer {
    /// Serves until the handle shuts the proxy down or is dropped, or the
    /// listener fails. Connections still open when it returns are aborted.
    pub async fn serve(self) {
        let Self {
            listener,
            policy,
            secrets,
            audit,
            auth_token,
            semaphore,
            mut shutdown_rx,
            allow_loopback_for_test,
            tls_config_override,
        } = self;
        let mut connections = tokio::task::JoinSet::new();
        match listener {
            ProxyListener::Tcp(tcp_listener) => loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    Some(joined) = connections.join_next(), if !connections.is_empty() => {
                        if let Err(error) = joined {
                            if error.is_panic() {
                                log::error!(target: "isolation", "an egress proxy connection panicked: {error}");
                            }
                        }
                    }
                    accepted = tcp_listener.accept() => {
                        let Ok((stream, _peer)) = accepted else { break };
                        let Ok(permit) = Arc::clone(&semaphore).try_acquire_owned() else {
                            drop(stream);
                            continue;
                        };
                        let policy = Arc::clone(&policy);
                        let secrets = Arc::clone(&secrets);
                        let audit = audit.clone();
                        let auth = auth_token.clone();
                        let tls_cfg = tls_config_override.clone();
                        connections.spawn(async move {
                            let _permit = permit;
                            let _ = handle_client(
                                stream,
                                policy,
                                secrets,
                                audit,
                                auth,
                                allow_loopback_for_test,
                                false,
                                tls_cfg,
                            )
                            .await;
                        });
                    }
                }
            },
            #[cfg(unix)]
            ProxyListener::Unix(unix_listener) => loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    Some(joined) = connections.join_next(), if !connections.is_empty() => {
                        if let Err(error) = joined {
                            if error.is_panic() {
                                log::error!(target: "isolation", "an egress proxy unix connection panicked: {error}");
                            }
                        }
                    }
                    accepted = unix_listener.accept() => {
                        let Ok((stream, _peer)) = accepted else { break };
                        let Ok(permit) = Arc::clone(&semaphore).try_acquire_owned() else {
                            drop(stream);
                            continue;
                        };
                        let policy = Arc::clone(&policy);
                        let secrets = Arc::clone(&secrets);
                        let audit = audit.clone();
                        let auth = auth_token.clone();
                        let tls_cfg = tls_config_override.clone();
                        connections.spawn(async move {
                            let _permit = permit;
                            let _ = handle_client(
                                stream,
                                policy,
                                secrets,
                                audit,
                                auth,
                                allow_loopback_for_test,
                                true,
                                tls_cfg,
                            )
                            .await;
                        });
                    }
                }
            },
        }
    }
}

/// Allocates a private `0o700` host directory for a single session's `AF_UNIX`
/// egress broker socket and returns `(socket_dir, socket_path)`.
#[cfg(unix)]
pub fn allocate_session_egress_socket_path(
    session_hint: &str,
) -> Result<(PathBuf, PathBuf), String> {
    use std::os::unix::fs::PermissionsExt as _;

    let clean: String = session_hint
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
    let seq = UNIX_SOCKET_SEQ.fetch_add(1, Ordering::Relaxed);
    let dir_name = format!(
        "waylode-egress-{}-{}-{seq}",
        if clean.is_empty() {
            "ses"
        } else {
            clean.as_str()
        },
        std::process::id()
    );
    let dir = std::env::temp_dir().join(dir_name);
    std::fs::create_dir_all(&dir)
        .map_err(|e| format!("failed to create session egress socket dir: {e}"))?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("failed to chmod 0700 session egress socket dir: {e}"))?;
    let sock_path = dir.join("proxy.sock");
    Ok((dir, sock_path))
}

/// Binds the async HTTP/CONNECT/TLS-reverse-proxy egress broker on a per-session
/// Unix domain socket (`AF_UNIX`) inside a `0o700` host directory.
///
/// When `container_accessible` is `true` (OCI containers running as `--user 1000:1000`),
/// the socket inode is `0o666` while its host parent directory remains `0o700` and ONLY
/// the socket file itself is bind-mounted into the container. For same-UID `bwrap`,
/// the socket inode is `0o600`.
#[cfg(unix)]
pub async fn start_unix_egress_proxy_with_audit(
    session_hint: &str,
    policy: EgressPolicy,
    secrets: ProxySecretStore,
    audit: EgressAuditLog,
    auth_token: Option<String>,
    container_accessible: bool,
) -> Result<(EgressProxyHandle, EgressProxyServer), String> {
    start_unix_egress_proxy_inner(
        session_hint,
        policy,
        secrets,
        audit,
        auth_token,
        container_accessible,
        false,
        None,
    )
    .await
}

#[cfg(unix)]
#[allow(clippy::too_many_arguments)]
async fn start_unix_egress_proxy_inner(
    session_hint: &str,
    policy: EgressPolicy,
    secrets: ProxySecretStore,
    audit: EgressAuditLog,
    auth_token: Option<String>,
    container_accessible: bool,
    allow_loopback_for_test: bool,
    tls_config_override: Option<Arc<rustls::ClientConfig>>,
) -> Result<(EgressProxyHandle, EgressProxyServer), String> {
    use std::os::unix::fs::PermissionsExt as _;

    let (dir, sock_path) = allocate_session_egress_socket_path(session_hint)?;
    let listener = match tokio::net::UnixListener::bind(&sock_path) {
        Ok(l) => l,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&dir);
            return Err(format!(
                "Fail-closed: failed to bind session egress Unix socket '{}': {e}",
                sock_path.display()
            ));
        }
    };
    let mode = if container_accessible { 0o666 } else { 0o600 };
    if let Err(e) = std::fs::set_permissions(&sock_path, std::fs::Permissions::from_mode(mode)) {
        let _ = std::fs::remove_file(&sock_path);
        let _ = std::fs::remove_dir_all(&dir);
        return Err(format!(
            "Fail-closed: failed to chmod session egress Unix socket '{}': {e}",
            sock_path.display()
        ));
    }
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server = EgressProxyServer {
        listener: ProxyListener::Unix(listener),
        policy: Arc::new(policy),
        secrets: Arc::new(secrets),
        audit: audit.clone(),
        auth_token: auth_token.map(Arc::new),
        semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_PROXY_CONNS)),
        shutdown_rx,
        allow_loopback_for_test,
        tls_config_override,
    };
    let handle = EgressProxyHandle {
        addr: SocketAddr::from((Ipv4Addr::LOCALHOST, 0)),
        socket_path: Some(sock_path),
        audit,
        shutdown_tx: Some(shutdown_tx),
        cleanup_dir: Some(dir),
    };
    Ok((handle, server))
}

/// Binds the async HTTP/CONNECT egress proxy on `127.0.0.1:0` with a fresh audit
/// log. It serves while the returned [`EgressProxyServer`] is driven.
pub async fn start_egress_proxy(
    policy: EgressPolicy,
    secrets: ProxySecretStore,
) -> Result<(EgressProxyHandle, EgressProxyServer), String> {
    start_egress_proxy_inner(policy, secrets, EgressAuditLog::default(), None, false).await
}

/// Binds the async HTTP/CONNECT egress proxy sharing `audit` (e.g. `commands::isolation::global_egress_audit_log()`)
/// and optional per-session `auth_token`. It serves while the returned
/// [`EgressProxyServer`] is driven.
pub async fn start_egress_proxy_with_audit(
    policy: EgressPolicy,
    secrets: ProxySecretStore,
    audit: EgressAuditLog,
    auth_token: Option<String>,
) -> Result<(EgressProxyHandle, EgressProxyServer), String> {
    start_egress_proxy_inner(policy, secrets, audit, auth_token, false).await
}

async fn start_egress_proxy_inner(
    policy: EgressPolicy,
    secrets: ProxySecretStore,
    audit: EgressAuditLog,
    auth_token: Option<String>,
    allow_loopback_for_test: bool,
) -> Result<(EgressProxyHandle, EgressProxyServer), String> {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .map_err(|e| format!("failed to bind egress proxy: {e}"))?;
    let addr = listener
        .local_addr()
        .map_err(|e| format!("failed to query proxy local_addr: {e}"))?;
    let (shutdown_tx, shutdown_rx) = oneshot::channel::<()>();
    let server = EgressProxyServer {
        listener: ProxyListener::Tcp(listener),
        policy: Arc::new(policy),
        secrets: Arc::new(secrets),
        audit: audit.clone(),
        auth_token: auth_token.map(Arc::new),
        semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_PROXY_CONNS)),
        shutdown_rx,
        allow_loopback_for_test,
        tls_config_override: None,
    };
    let handle = EgressProxyHandle {
        addr,
        socket_path: None,
        audit,
        shutdown_tx: Some(shutdown_tx),
        cleanup_dir: None,
    };
    Ok((handle, server))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

async fn write_error_response<S: AsyncWrite + Unpin>(
    stream: &mut S,
    status: u16,
    reason: &str,
    body: &str,
) -> std::io::Result<()> {
    let resp = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(resp.as_bytes()).await?;
    stream.flush().await
}

/// Reads a single `\n`-terminated header line without ever allocating more than `remaining_cap` bytes.
async fn read_bounded_line<S: AsyncRead + Unpin>(
    reader: &mut BufReader<S>,
    remaining_cap: usize,
) -> Result<Option<(String, usize)>, String> {
    let mut line = Vec::new();
    loop {
        let available = reader
            .fill_buf()
            .await
            .map_err(|e| format!("proxy read error: {e}"))?;
        if available.is_empty() {
            if line.is_empty() {
                return Ok(None);
            }
            let s = String::from_utf8_lossy(&line).into_owned();
            return Ok(Some((s, line.len())));
        }
        let nl_pos = available.iter().position(|&b| b == b'\n');
        let take = nl_pos.map_or(available.len(), |idx| idx + 1);
        if line.len() + take > remaining_cap {
            return Err("header exceeds 64 KiB cap".into());
        }
        line.extend_from_slice(&available[..take]);
        reader.consume(take);
        if nl_pos.is_some() {
            let s = String::from_utf8_lossy(&line).into_owned();
            return Ok(Some((s, line.len())));
        }
    }
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

fn check_proxy_authorization(head_lines: &[String], expected_token: Option<&str>) -> bool {
    let Some(expected) = expected_token else {
        return true;
    };
    for line in head_lines.iter().skip(1) {
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("proxy-authorization") {
                let v = val.trim();
                if let Some(bearer) = v
                    .strip_prefix("Bearer ")
                    .or_else(|| v.strip_prefix("bearer "))
                {
                    if ct_eq(bearer.trim().as_bytes(), expected.as_bytes()) {
                        return true;
                    }
                }
                if let Some(b64) = v
                    .strip_prefix("Basic ")
                    .or_else(|| v.strip_prefix("basic "))
                {
                    if let Ok(decoded) =
                        base64::engine::general_purpose::STANDARD.decode(b64.trim())
                    {
                        if let Ok(creds) = std::str::from_utf8(&decoded) {
                            let pass = creds.split_once(':').map(|(_, p)| p).unwrap_or(creds);
                            if ct_eq(pass.as_bytes(), expected.as_bytes()) {
                                return true;
                            }
                        }
                    }
                }
            }
        }
    }
    false
}

/// Parses an origin-bound TLS reverse-proxy target of the form:
/// `/_waylode_tls/<host>[:<port>][/<path>[?<query>]]`
/// returning `(host, port, canonical_https_origin, path, query)`.
pub(crate) fn parse_reverse_proxy_target(
    target: &str,
) -> Option<(String, u16, String, String, String)> {
    let rest = target.strip_prefix(REVERSE_PROXY_PREFIX)?;
    let (authority, path_and_query) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, "/"),
    };
    if authority.is_empty() || authority.contains('@') || authority.contains('?') {
        return None;
    }
    let (host, port) = split_host_port(authority, 443);
    if host.is_empty() || port == 0 {
        return None;
    }
    let origin = if port == 443 {
        canonical_origin(&format!("https://{host}"))?
    } else {
        canonical_origin(&format!("https://{host}:{port}"))?
    };
    let (path, query) = match path_and_query.split_once('?') {
        Some((p, q)) => (p.to_owned(), q.to_owned()),
        None => (path_and_query.to_owned(), String::new()),
    };
    Some((host, port, origin, path, query))
}

fn parse_content_length(head_lines: &[String]) -> Option<usize> {
    for line in head_lines.iter().skip(1) {
        if let Some((name, val)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                return val.trim().parse::<usize>().ok();
            }
        }
    }
    None
}

#[allow(clippy::too_many_arguments)]
async fn handle_client<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    policy: Arc<EgressPolicy>,
    secrets: Arc<ProxySecretStore>,
    audit: EgressAuditLog,
    auth_token: Option<Arc<String>>,
    allow_loopback_for_test: bool,
    over_session_unix_socket: bool,
    tls_config_override: Option<Arc<rustls::ClientConfig>>,
) -> Result<(), String> {
    let mut reader = BufReader::new(stream);
    let mut head_lines: Vec<String> = Vec::new();
    let mut total_bytes = 0usize;

    let read_result = tokio::time::timeout(PROXY_HEAD_TIMEOUT, async {
        loop {
            let remaining = MAX_REQUEST_HEAD_BYTES.saturating_sub(total_bytes);
            if remaining == 0 {
                return Err("header exceeds 64 KiB cap".to_owned());
            }
            match read_bounded_line(&mut reader, remaining).await? {
                None => return Ok(false),
                Some((line, n)) => {
                    total_bytes += n;
                    if line == "\r\n" || line == "\n" {
                        return Ok(true);
                    }
                    head_lines.push(line.trim_end_matches(&['\r', '\n'][..]).to_owned());
                }
            }
        }
    })
    .await;

    match read_result {
        Ok(Ok(true)) => {}
        Ok(Ok(false)) => return Ok(()),
        Ok(Err(_)) => {
            let mut s = reader.into_inner();
            let _ =
                write_error_response(&mut s, 431, "Request Header Fields Too Large", "too large")
                    .await;
            return Ok(());
        }
        Err(_) => {
            let mut s = reader.into_inner();
            let _ =
                write_error_response(&mut s, 408, "Request Timeout", "header read timeout").await;
            return Ok(());
        }
    }

    let Some(request_line) = head_lines.first() else {
        return Ok(());
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or_default().to_owned();
    let target = parts.next().unwrap_or_default().to_owned();
    let version = parts.next().unwrap_or("HTTP/1.1").to_owned();

    // Preserve any body bytes already buffered by `BufReader` before unwrapping.
    let buffered_body_prefix = reader.buffer().to_vec();
    let mut client = reader.into_inner();

    let is_reverse_proxy = target.starts_with(REVERSE_PROXY_PREFIX);
    // Requests arriving over the private per-session Unix socket are already
    // isolated to that single session; reverse-proxy SDK calls do not attach
    // `Proxy-Authorization`, whereas TCP proxy calls still require it.
    let auth_ok = (over_session_unix_socket && is_reverse_proxy)
        || check_proxy_authorization(&head_lines, auth_token.as_deref().map(String::as_str));
    if !auth_ok {
        audit.record(EgressAuditEntry {
            timestamp_secs: now_secs(),
            method,
            target_host: String::new(),
            target_origin: String::new(),
            decision: EgressDecision::BlockedUnauthorized,
            credential_injected: false,
            detail: "missing or invalid Proxy-Authorization token".into(),
        });
        let _ = write_error_response(
            &mut client,
            407,
            "Proxy Authentication Required",
            "Proxy authentication required",
        )
        .await;
        return Ok(());
    }

    if is_reverse_proxy {
        return handle_tls_reverse_proxy(
            client,
            &method,
            &target,
            &version,
            &head_lines,
            buffered_body_prefix,
            &policy,
            &secrets,
            &audit,
            allow_loopback_for_test,
            tls_config_override,
        )
        .await;
    }

    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = split_host_port(&target, 443);
        let origin = format!("https://{host}:{port}");
        let host_decision = evaluate_egress_host(&policy, &host, allow_loopback_for_test);
        if host_decision != EgressDecision::Allowed {
            audit.record(EgressAuditEntry {
                timestamp_secs: now_secs(),
                method: method.clone(),
                target_host: host.clone(),
                target_origin: origin,
                decision: host_decision,
                credential_injected: false,
                detail: format!("blocked CONNECT to {host}"),
            });
            let _ = write_error_response(
                &mut client,
                403,
                "Forbidden",
                "Blocked by Waylode egress policy",
            )
            .await;
            return Ok(());
        }

        let validated_addrs =
            match resolve_and_validate_addrs(&host, port, allow_loopback_for_test).await {
                Ok(addrs) => addrs,
                Err((decision, detail)) => {
                    audit.record(EgressAuditEntry {
                        timestamp_secs: now_secs(),
                        method: method.clone(),
                        target_host: host.clone(),
                        target_origin: origin,
                        decision,
                        credential_injected: false,
                        detail,
                    });
                    let _ = write_error_response(
                        &mut client,
                        403,
                        "Forbidden",
                        "Blocked by Waylode egress policy",
                    )
                    .await;
                    return Ok(());
                }
            };

        audit.record(EgressAuditEntry {
            timestamp_secs: now_secs(),
            method: method.clone(),
            target_host: host.clone(),
            target_origin: origin,
            decision: EgressDecision::Allowed,
            credential_injected: false,
            detail: "CONNECT tunnel admitted".into(),
        });

        let upstream = TcpStream::connect(validated_addrs.as_slice())
            .await
            .map_err(|e| format!("CONNECT upstream failed: {e}"))?;
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
            .map_err(|e| format!("failed to write 200 Connection Established: {e}"))?;
        let mut upstream = upstream;
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        return Ok(());
    }

    let parsed_url = match Url::parse(&target) {
        Ok(u) => u,
        Err(_) => {
            audit.record(EgressAuditEntry {
                timestamp_secs: now_secs(),
                method,
                target_host: String::new(),
                target_origin: String::new(),
                decision: EgressDecision::BlockedInvalidTarget,
                credential_injected: false,
                detail: "invalid absolute proxy URL".into(),
            });
            let _ =
                write_error_response(&mut client, 400, "Bad Request", "Invalid proxy URL").await;
            return Ok(());
        }
    };

    let host = parsed_url
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_owned();
    let port = parsed_url.port_or_known_default().unwrap_or(80);
    let origin = canonical_origin(parsed_url.as_str()).unwrap_or_default();
    let host_decision = evaluate_egress_host(&policy, &host, allow_loopback_for_test);
    if host_decision != EgressDecision::Allowed {
        audit.record(EgressAuditEntry {
            timestamp_secs: now_secs(),
            method: method.clone(),
            target_host: host.clone(),
            target_origin: origin,
            decision: host_decision,
            credential_injected: false,
            detail: format!("blocked HTTP request to {host}"),
        });
        let _ = write_error_response(
            &mut client,
            403,
            "Forbidden",
            "Blocked by Waylode egress policy",
        )
        .await;
        return Ok(());
    }

    let validated_addrs =
        match resolve_and_validate_addrs(&host, port, allow_loopback_for_test).await {
            Ok(addrs) => addrs,
            Err((decision, detail)) => {
                audit.record(EgressAuditEntry {
                    timestamp_secs: now_secs(),
                    method: method.clone(),
                    target_host: host.clone(),
                    target_origin: origin,
                    decision,
                    credential_injected: false,
                    detail,
                });
                let _ = write_error_response(
                    &mut client,
                    403,
                    "Forbidden",
                    "Blocked by Waylode egress policy",
                )
                .await;
                return Ok(());
            }
        };

    let injected_headers = matching_credential_headers(&policy, &secrets, &origin);
    audit.record(EgressAuditEntry {
        timestamp_secs: now_secs(),
        method: method.clone(),
        target_host: host.clone(),
        target_origin: origin.clone(),
        decision: EgressDecision::Allowed,
        credential_injected: !injected_headers.is_empty(),
        detail: "HTTP request forwarded".into(),
    });

    let mut upstream = TcpStream::connect(validated_addrs.as_slice())
        .await
        .map_err(|e| format!("HTTP upstream connect failed: {e}"))?;

    let path_and_query = match parsed_url.query() {
        Some(q) => format!("{}?{q}", parsed_url.path()),
        None => parsed_url.path().to_owned(),
    };
    let mut outbound_req = format!("{method} {path_and_query} {version}\r\n");

    let injected_names: Vec<String> = injected_headers
        .iter()
        .map(|(k, _)| k.to_ascii_lowercase())
        .collect();
    let mut saw_connection = false;
    for header in head_lines.iter().skip(1) {
        let lower = header.to_ascii_lowercase();
        if lower.starts_with("proxy-connection:") || lower.starts_with("proxy-authorization:") {
            continue;
        }
        if let Some((name, _)) = header.split_once(':') {
            if injected_names.contains(&name.trim().to_ascii_lowercase()) {
                continue;
            }
            if name.trim().eq_ignore_ascii_case("connection") {
                saw_connection = true;
            }
        }
        outbound_req.push_str(header);
        outbound_req.push_str("\r\n");
    }
    if !saw_connection {
        outbound_req.push_str("Connection: close\r\n");
    }
    for (name, val) in &injected_headers {
        outbound_req.push_str(&format!("{name}: {val}\r\n"));
    }
    outbound_req.push_str("\r\n");

    upstream
        .write_all(outbound_req.as_bytes())
        .await
        .map_err(|e| format!("upstream write error: {e}"))?;
    if !buffered_body_prefix.is_empty() {
        upstream
            .write_all(&buffered_body_prefix)
            .await
            .map_err(|e| format!("upstream body prefix write error: {e}"))?;
    }

    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    Ok(())
}

/// Origin-bound local reverse-proxy mode: accepts plain HTTP over the session
/// socket (`/_waylode_tls/<host>[:<port>]/<path>`), enforces allowlist + SSRF +
/// DNS-rebinding IP checks, attaches real API keys or AWS SigV4 headers on the
/// host, and opens a verified TLS connection (using OS roots, never MITM CA)
/// to the exact allowlisted HTTPS upstream.
#[allow(clippy::too_many_arguments)]
async fn handle_tls_reverse_proxy<S: AsyncRead + AsyncWrite + Unpin>(
    mut client: S,
    method: &str,
    target: &str,
    version: &str,
    head_lines: &[String],
    mut buffered_body_prefix: Vec<u8>,
    policy: &EgressPolicy,
    secrets: &ProxySecretStore,
    audit: &EgressAuditLog,
    allow_loopback_for_test: bool,
    tls_config_override: Option<Arc<rustls::ClientConfig>>,
) -> Result<(), String> {
    let Some((host, port, origin, path, query)) = parse_reverse_proxy_target(target) else {
        audit.record(EgressAuditEntry {
            timestamp_secs: now_secs(),
            method: method.to_owned(),
            target_host: String::new(),
            target_origin: String::new(),
            decision: EgressDecision::BlockedInvalidTarget,
            credential_injected: false,
            detail: "invalid reverse-proxy target".into(),
        });
        let _ = write_error_response(
            &mut client,
            400,
            "Bad Request",
            "Invalid reverse-proxy target",
        )
        .await;
        return Ok(());
    };

    let host_decision = evaluate_egress_host(policy, &host, allow_loopback_for_test);
    if host_decision != EgressDecision::Allowed {
        audit.record(EgressAuditEntry {
            timestamp_secs: now_secs(),
            method: method.to_owned(),
            target_host: host.clone(),
            target_origin: origin,
            decision: host_decision,
            credential_injected: false,
            detail: format!("blocked TLS reverse-proxy request to {host}"),
        });
        let _ = write_error_response(
            &mut client,
            403,
            "Forbidden",
            "Blocked by Waylode egress policy",
        )
        .await;
        return Ok(());
    }

    let validated_addrs =
        match resolve_and_validate_addrs(&host, port, allow_loopback_for_test).await {
            Ok(addrs) => addrs,
            Err((decision, detail)) => {
                audit.record(EgressAuditEntry {
                    timestamp_secs: now_secs(),
                    method: method.to_owned(),
                    target_host: host.clone(),
                    target_origin: origin,
                    decision,
                    credential_injected: false,
                    detail,
                });
                let _ = write_error_response(
                    &mut client,
                    403,
                    "Forbidden",
                    "Blocked by Waylode egress policy",
                )
                .await;
                return Ok(());
            }
        };

    let host_header = if port == 443 {
        host.clone()
    } else {
        format!("{host}:{port}")
    };

    let mut injected_headers = matching_tls_credential_headers(policy, secrets, &origin);
    let sigv4_binding = matching_aws_sigv4_binding(policy, &origin);

    // If AWS SigV4 signing is bound for this exact origin, read the bounded request
    // body so the host can compute the canonical SHA-256 payload digest and signature.
    let mut sigv4_body: Option<Vec<u8>> = None;
    if let Some(binding) = sigv4_binding {
        let content_len = parse_content_length(head_lines).unwrap_or(0);
        if content_len > MAX_SIGV4_BODY_BYTES {
            let _ = write_error_response(
                &mut client,
                413,
                "Payload Too Large",
                "SigV4 request body exceeds limit",
            )
            .await;
            return Ok(());
        }
        let mut body = std::mem::take(&mut buffered_body_prefix);
        if body.len() < content_len {
            let remaining = content_len - body.len();
            let mut rest = vec![0u8; remaining];
            client
                .read_exact(&mut rest)
                .await
                .map_err(|e| format!("failed reading SigV4 request body: {e}"))?;
            body.extend_from_slice(&rest);
        }
        body.truncate(content_len);
        let (amz_date, date_stamp) = format_amz_utc_timestamp(SystemTime::now());
        if let Some(sigv4_headers) = compute_aws_sigv4_headers(
            method,
            &path,
            &query,
            &host_header,
            &body,
            binding,
            secrets,
            &amz_date,
            &date_stamp,
        ) {
            injected_headers.extend(sigv4_headers);
        }
        sigv4_body = Some(body);
    }

    let tls_config = match tls_config_override {
        Some(cfg) => cfg,
        None => crate::remote::tunnel::relay_tls_client_config()
            .map_err(|e| format!("TLS reverse-proxy root store error: {e}"))?,
    };
    let server_name = rustls::pki_types::ServerName::try_from(host.clone())
        .map_err(|e| format!("invalid TLS SNI server name '{host}': {e}"))?;

    let tcp = TcpStream::connect(validated_addrs.as_slice())
        .await
        .map_err(|e| format!("TLS reverse-proxy upstream TCP connect failed: {e}"))?;
    let connector = tokio_rustls::TlsConnector::from(tls_config);
    let mut upstream = connector
        .connect(server_name, tcp)
        .await
        .map_err(|e| format!("TLS reverse-proxy handshake failed for {host}: {e}"))?;

    audit.record(EgressAuditEntry {
        timestamp_secs: now_secs(),
        method: method.to_owned(),
        target_host: host.clone(),
        target_origin: origin,
        decision: EgressDecision::Allowed,
        credential_injected: !injected_headers.is_empty(),
        detail: "TLS reverse-proxy request forwarded".into(),
    });

    let path_and_query = if query.is_empty() {
        path
    } else {
        format!("{path}?{query}")
    };
    let mut outbound_req = format!("{method} {path_and_query} {version}\r\n");
    outbound_req.push_str(&format!("Host: {host_header}\r\n"));

    let injected_names: Vec<String> = injected_headers
        .iter()
        .map(|(k, _)| k.to_ascii_lowercase())
        .collect();
    for header in head_lines.iter().skip(1) {
        let lower = header.to_ascii_lowercase();
        if lower.starts_with("proxy-connection:")
            || lower.starts_with("proxy-authorization:")
            || lower.starts_with("host:")
            || lower.starts_with("connection:")
        {
            continue;
        }
        if let Some((name, _)) = header.split_once(':') {
            if injected_names.contains(&name.trim().to_ascii_lowercase()) {
                continue;
            }
        }
        outbound_req.push_str(header);
        outbound_req.push_str("\r\n");
    }
    outbound_req.push_str("Connection: close\r\n");
    for (name, val) in &injected_headers {
        outbound_req.push_str(&format!("{name}: {val}\r\n"));
    }
    outbound_req.push_str("\r\n");

    upstream
        .write_all(outbound_req.as_bytes())
        .await
        .map_err(|e| format!("TLS upstream header write error: {e}"))?;
    if let Some(body) = sigv4_body {
        if !body.is_empty() {
            upstream
                .write_all(&body)
                .await
                .map_err(|e| format!("TLS upstream SigV4 body write error: {e}"))?;
        }
        upstream
            .flush()
            .await
            .map_err(|e| format!("TLS upstream flush error: {e}"))?;
        let _ = tokio::io::copy(&mut upstream, &mut client).await;
    } else {
        if !buffered_body_prefix.is_empty() {
            upstream
                .write_all(&buffered_body_prefix)
                .await
                .map_err(|e| format!("TLS upstream body prefix write error: {e}"))?;
        }
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    }
    Ok(())
}

fn split_host_port(authority: &str, default_port: u16) -> (String, u16) {
    if let Some(rest) = authority.strip_prefix('[') {
        if let Some((ip6, port_part)) = rest.split_once(']') {
            let port = port_part
                .strip_prefix(':')
                .and_then(|p| p.parse::<u16>().ok())
                .unwrap_or(default_port);
            return (ip6.trim_end_matches('.').to_owned(), port);
        }
    }
    if let Some((h, p)) = authority.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            return (h.trim_end_matches('.').to_owned(), port);
        }
    }
    (authority.trim_end_matches('.').to_owned(), default_port)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::isolation::policy::CredentialBinding;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Binds a proxy that may dial loopback and serves it on the test's
    /// runtime until the returned handle is shut down or dropped.
    async fn start_egress_proxy_for_test(
        policy: EgressPolicy,
        secrets: ProxySecretStore,
        auth_token: Option<String>,
    ) -> Result<EgressProxyHandle, String> {
        let (handle, server) =
            start_egress_proxy_inner(policy, secrets, EgressAuditLog::default(), auth_token, true)
                .await?;
        tokio::spawn(server.serve());
        Ok(handle)
    }

    #[test]
    fn blocks_raw_ips_metadata_ssrf_trailing_dots_and_unlisted_domains() {
        let policy = EgressPolicy {
            mode: EgressMode::Allowlist,
            allowed_domains: vec!["api.anthropic.com".into(), "*.github.com".into()],
            deny_raw_ips: true,
            ..Default::default()
        };

        assert_eq!(
            evaluate_egress_host(&policy, "api.anthropic.com.", false),
            EgressDecision::Allowed
        );
        assert_eq!(
            evaluate_egress_host(&policy, "api.github.com", false),
            EgressDecision::Allowed
        );
        assert_eq!(
            evaluate_egress_host(&policy, "evil.example.com", false),
            EgressDecision::BlockedAllowlist
        );
        for ssrf in [
            "169.254.169.254",
            "100.100.100.200",
            "metadata.google.internal.",
            "fd00:ec2::254",
        ] {
            assert_eq!(
                evaluate_egress_host(&policy, ssrf, false),
                EgressDecision::BlockedMetadataSsrf,
                "{ssrf} must be blocked as metadata SSRF"
            );
        }
        for raw_ip in [
            "1.1.1.1",
            "127.0.0.1",
            "::1",
            "2130706433",
            "0x7f000001",
            "0177.0.0.1",
            "localhost.",
        ] {
            assert_eq!(
                evaluate_egress_host(&policy, raw_ip, false),
                EgressDecision::BlockedRawIp,
                "{raw_ip} must be blocked"
            );
        }
    }

    #[test]
    fn resolved_ip_filter_blocks_private_nat64_6to4_benchmark_ipv4_compat_and_mapped() {
        for blocked in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "100.100.100.200",
            "198.18.0.1",
            "198.19.255.254",
            "0.0.0.0",
            "::1",
            "::",
            "fe80::1",
            "fc00::1",
            "fd00:ec2::254",
            "64:ff9b::127.0.0.1",
            "64:ff9b::a9fe:a9fe",
            "2002:7f00:0001::",
            "::127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:127.0.0.1",
        ] {
            let ip: IpAddr = blocked.parse().unwrap();
            assert!(is_blocked_resolved_ip(ip), "{blocked} must be blocked");
        }
        for public_ip in ["93.184.216.34", "1.1.1.1", "2606:4700:4700::1111"] {
            let ip: IpAddr = public_ip.parse().unwrap();
            assert!(!is_blocked_resolved_ip(ip), "{public_ip} must be allowed");
        }
    }

    #[test]
    fn plaintext_http_443_or_https_origin_never_gets_plaintext_header_injection() {
        let policy = EgressPolicy {
            mode: EgressMode::Allowlist,
            allowed_domains: vec!["api.anthropic.com".into()],
            credential_bindings: vec![CredentialBinding {
                env_var: "ANTHROPIC_API_KEY".into(),
                allowed_origins: vec!["https://api.anthropic.com".into()],
                header_name: "x-api-key".into(),
                header_prefix: None,
            }],
            ..Default::default()
        };
        let mut secrets = ProxySecretStore::default();
        secrets
            .secrets_by_env
            .insert("ANTHROPIC_API_KEY".into(), "secret".into());

        // Never inject over non-HTTP origins.
        assert!(
            matching_credential_headers(&policy, &secrets, "https://api.anthropic.com").is_empty()
        );
        assert!(
            matching_credential_headers(&policy, &secrets, "http://api.anthropic.com").is_empty()
        );
    }

    #[test]
    fn sanitized_env_strips_real_keys_and_sets_proxy_vars() {
        let policy = EgressPolicy {
            mode: EgressMode::Allowlist,
            credential_bindings: vec![CredentialBinding {
                env_var: "ANTHROPIC_API_KEY".into(),
                allowed_origins: vec!["http://127.0.0.1:8080".into()],
                header_name: "x-api-key".into(),
                header_prefix: None,
            }],
            ..Default::default()
        };
        let env = vec![(
            "ANTHROPIC_API_KEY".to_string(),
            "sk-ant-real-secret-123".to_string(),
        )];
        let clean = sanitized_child_env(&env, &policy, "http://waylode:tok@127.0.0.1:45678");
        assert_ne!(
            clean.get("ANTHROPIC_API_KEY").unwrap(),
            "sk-ant-real-secret-123"
        );
        assert!(clean
            .get("ANTHROPIC_API_KEY")
            .unwrap()
            .starts_with("waylode-proxy-placeholder:"));
        for var in [
            "HTTP_PROXY",
            "HTTPS_PROXY",
            "ALL_PROXY",
            "http_proxy",
            "https_proxy",
            "all_proxy",
        ] {
            assert_eq!(
                clean.get(var).unwrap(),
                "http://waylode:tok@127.0.0.1:45678",
                "{var} must carry authenticated proxy URL"
            );
        }
    }

    #[tokio::test]
    async fn proxy_requires_auth_injects_only_for_bound_http_origin_and_caps_headers() {
        let allowed_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let allowed_port = allowed_listener.local_addr().unwrap().port();
        let other_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let other_port = other_listener.local_addr().unwrap().port();

        let echo_task = |listener: TcpListener| {
            tokio::spawn(async move {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = vec![0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&buf[..n]).into_owned();
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    req_str.len(),
                    req_str
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            })
        };
        let t1 = echo_task(allowed_listener);
        let t2 = echo_task(other_listener);

        let policy = EgressPolicy {
            mode: EgressMode::Allowlist,
            allowed_domains: vec!["127.0.0.1".into()],
            deny_raw_ips: true,
            inject_credential_origins: vec![format!("http://127.0.0.1:{allowed_port}")],
            credential_bindings: vec![CredentialBinding {
                env_var: "ANTHROPIC_API_KEY".into(),
                allowed_origins: vec![format!("http://127.0.0.1:{allowed_port}")],
                header_name: "x-api-key".into(),
                header_prefix: None,
            }],
            aws_sigv4_bindings: Vec::new(),
        };
        let mut secrets = ProxySecretStore::default();
        secrets
            .secrets_by_env
            .insert("ANTHROPIC_API_KEY".into(), "real-top-secret".into());

        let proxy = start_egress_proxy_for_test(policy, secrets, Some("ses-tok".into()))
            .await
            .unwrap();

        // 0. Unauthenticated request receives 407 Proxy Authentication Required.
        let mut c0 = TcpStream::connect(proxy.addr).await.unwrap();
        c0.write_all(
            b"CONNECT evil.example.com:443 HTTP/1.1\r\nHost: evil.example.com:443\r\n\r\n",
        )
        .await
        .unwrap();
        let mut resp0 = String::new();
        c0.read_to_string(&mut resp0).await.unwrap();
        assert!(resp0.starts_with("HTTP/1.1 407"), "resp0={resp0}");

        // 1. Authenticated request to bound origin gets real key injected (and Proxy-Authorization stripped).
        let mut c1 = TcpStream::connect(proxy.addr).await.unwrap();
        let req1 = format!(
            "GET http://127.0.0.1:{allowed_port}/v1/messages HTTP/1.1\r\nHost: 127.0.0.1:{allowed_port}\r\nProxy-Authorization: Bearer ses-tok\r\nx-api-key: waylode-proxy-placeholder\r\nConnection: close\r\n\r\n"
        );
        c1.write_all(req1.as_bytes()).await.unwrap();
        let mut resp1 = String::new();
        c1.read_to_string(&mut resp1).await.unwrap();
        assert!(
            resp1.contains("x-api-key: real-top-secret"),
            "resp1={resp1}"
        );
        assert!(!resp1.contains("waylode-proxy-placeholder"));
        assert!(!resp1.contains("ses-tok"));

        // 2. Request to unbound origin NEVER receives the credential.
        let mut c2 = TcpStream::connect(proxy.addr).await.unwrap();
        let req2 = format!(
            "GET http://127.0.0.1:{other_port}/steal HTTP/1.1\r\nHost: 127.0.0.1:{other_port}\r\nProxy-Authorization: Bearer ses-tok\r\nConnection: close\r\n\r\n"
        );
        c2.write_all(req2.as_bytes()).await.unwrap();
        let mut resp2 = String::new();
        c2.read_to_string(&mut resp2).await.unwrap();
        assert!(
            !resp2.contains("real-top-secret"),
            "secret leaked to wrong origin: {resp2}"
        );

        // 3. Oversized header (>64 KiB) returns 431 cleanly without unbounded buffering.
        let mut c3 = TcpStream::connect(proxy.addr).await.unwrap();
        let huge = "X-Big: ".to_owned() + &"a".repeat(70 * 1024) + "\r\n";
        let _ = c3
            .write_all(
                format!("GET http://127.0.0.1:{other_port}/ HTTP/1.1\r\n{huge}\r\n").as_bytes(),
            )
            .await;
        let mut resp3 = String::new();
        let _ = c3.read_to_string(&mut resp3).await;
        assert!(resp3.starts_with("HTTP/1.1 431"), "resp3={resp3}");

        let audit = proxy.audit.snapshot(10);
        assert!(audit
            .iter()
            .any(|e| e.decision == EgressDecision::BlockedUnauthorized));

        let _ = tokio::join!(t1, t2);
        proxy.shutdown();
    }

    #[test]
    fn reverse_proxy_target_parser_extracts_origin_path_and_query() {
        let (host, port, origin, path, query) =
            parse_reverse_proxy_target("/_waylode_tls/api.anthropic.com/v1/messages?beta=true")
                .unwrap();
        assert_eq!(host, "api.anthropic.com");
        assert_eq!(port, 443);
        assert_eq!(origin, "https://api.anthropic.com");
        assert_eq!(path, "/v1/messages");
        assert_eq!(query, "beta=true");

        let (host2, port2, origin2, path2, query2) =
            parse_reverse_proxy_target("/_waylode_tls/127.0.0.1:8443/v1/chat").unwrap();
        assert_eq!(host2, "127.0.0.1");
        assert_eq!(port2, 8443);
        assert_eq!(origin2, "https://127.0.0.1:8443");
        assert_eq!(path2, "/v1/chat");
        assert_eq!(query2, "");

        assert!(parse_reverse_proxy_target("/_waylode_tls/user@evil.com/").is_none());
        assert!(parse_reverse_proxy_target("/not-reverse/api.anthropic.com/").is_none());
    }

    #[test]
    fn aws_sigv4_host_signing_and_child_env_sanitization() {
        let binding = AwsSigV4Binding {
            allowed_origins: vec!["https://bedrock-runtime.us-east-1.amazonaws.com".into()],
            region: "us-east-1".into(),
            service: "bedrock".into(),
            access_key_env: "AWS_ACCESS_KEY_ID".into(),
            secret_key_env: "AWS_SECRET_ACCESS_KEY".into(),
            session_token_env: Some("AWS_SESSION_TOKEN".into()),
        };
        let policy = EgressPolicy {
            mode: EgressMode::Allowlist,
            allowed_domains: vec!["bedrock-runtime.us-east-1.amazonaws.com".into()],
            aws_sigv4_bindings: vec![binding.clone()],
            ..Default::default()
        };
        let mut secrets = ProxySecretStore::default();
        secrets
            .secrets_by_env
            .insert("AWS_ACCESS_KEY_ID".into(), "AKIAEXAMPLE123".into());
        secrets.secrets_by_env.insert(
            "AWS_SECRET_ACCESS_KEY".into(),
            "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
        );
        secrets
            .secrets_by_env
            .insert("AWS_SESSION_TOKEN".into(), "session-tok-xyz".into());

        // Child env must NEVER contain real AWS signing secrets.
        let child = sanitized_child_env(
            &[
                ("AWS_ACCESS_KEY_ID".into(), "AKIAEXAMPLE123".into()),
                (
                    "AWS_SECRET_ACCESS_KEY".into(),
                    "wJalrXUtnFEMI/K7MDENG/bPxRfiCYEXAMPLEKEY".into(),
                ),
                ("AWS_SESSION_TOKEN".into(), "session-tok-xyz".into()),
            ],
            &policy,
            "",
        );
        assert_eq!(
            child.get("AWS_ACCESS_KEY_ID").map(String::as_str),
            Some("waylode-proxy-placeholder:AWS_ACCESS_KEY_ID")
        );
        assert_eq!(
            child.get("AWS_SECRET_ACCESS_KEY").map(String::as_str),
            Some("waylode-proxy-placeholder:AWS_SECRET_ACCESS_KEY")
        );
        assert_eq!(
            child.get("AWS_SESSION_TOKEN").map(String::as_str),
            Some("waylode-proxy-placeholder:AWS_SESSION_TOKEN")
        );

        let headers = compute_aws_sigv4_headers(
            "POST",
            "/model/anthropic.claude/invoke",
            "",
            "bedrock-runtime.us-east-1.amazonaws.com",
            br#"{"prompt":"hi"}"#,
            &binding,
            &secrets,
            "20261211T120000Z",
            "20261211",
        )
        .unwrap();
        let auth = headers
            .iter()
            .find(|(k, _)| k == "authorization")
            .map(|(_, v)| v.as_str())
            .unwrap();
        assert!(auth.starts_with(
            "AWS4-HMAC-SHA256 Credential=AKIAEXAMPLE123/20261211/us-east-1/bedrock/aws4_request, SignedHeaders=host;x-amz-content-sha256;x-amz-date;x-amz-security-token, Signature="
        ));
        assert!(!auth.contains("wJalrXUtnFEMI"));
        assert!(headers
            .iter()
            .any(|(k, v)| k == "x-amz-security-token" && v == "session-tok-xyz"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn unix_socket_egress_proxy_enforces_allowlist_and_cleans_up_on_drop() {
        let policy = EgressPolicy {
            mode: EgressMode::Allowlist,
            allowed_domains: vec!["api.anthropic.com".into()],
            deny_raw_ips: true,
            ..Default::default()
        };
        let (handle, server) = start_unix_egress_proxy_with_audit(
            "test-unix",
            policy,
            ProxySecretStore::default(),
            EgressAuditLog::default(),
            Some("unix-tok".into()),
            false,
        )
        .await
        .unwrap();
        let sock_path = handle.socket_path.clone().unwrap();
        assert!(sock_path.exists());
        let serve_task = tokio::spawn(server.serve());

        // Blocked domain over reverse-proxy route returns 403 Forbidden.
        let mut client = tokio::net::UnixStream::connect(&sock_path).await.unwrap();
        client
            .write_all(
                b"GET /_waylode_tls/evil.example.com/steal HTTP/1.1\r\nHost: evil.example.com\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let mut resp = String::new();
        client.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 403"), "resp={resp}");

        // SSRF metadata IP over reverse-proxy route returns 403 Forbidden.
        let mut c_meta = tokio::net::UnixStream::connect(&sock_path).await.unwrap();
        c_meta
            .write_all(
                b"GET /_waylode_tls/169.254.169.254/latest/meta-data/ HTTP/1.1\r\nHost: 169.254.169.254\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let mut resp_meta = String::new();
        c_meta.read_to_string(&mut resp_meta).await.unwrap();
        assert!(
            resp_meta.starts_with("HTTP/1.1 403"),
            "resp_meta={resp_meta}"
        );

        handle.shutdown();
        let _ = serve_task.await;
        assert!(
            !sock_path.exists(),
            "Unix socket must be removed on shutdown"
        );
    }
}
