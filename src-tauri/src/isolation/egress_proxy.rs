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

use crate::isolation::policy::{EgressMode, EgressPolicy};
use base64::Engine as _;
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Semaphore};
use url::Url;

pub const DEFAULT_AUDIT_CAPACITY: usize = 1024;
const MAX_REQUEST_HEAD_BYTES: usize = 64 * 1024;
const MAX_CONCURRENT_PROXY_CONNS: usize = 128;
const PROXY_HEAD_TIMEOUT: Duration = Duration::from_secs(15);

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

/// Builds a sanitized child environment map:
/// - Strips every real secret named in `policy.credential_bindings` (replacing with placeholder).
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
    out
}

/// Running Tokio loopback egress proxy handle. Shuts down cleanly on [`EgressProxyHandle::shutdown`] or drop.
pub struct EgressProxyHandle {
    pub addr: SocketAddr,
    pub audit: EgressAuditLog,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

impl EgressProxyHandle {
    pub fn proxy_url(&self) -> String {
        format!("http://{}", self.addr)
    }

    pub fn shutdown(mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

impl Drop for EgressProxyHandle {
    fn drop(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
    }
}

/// The accept loop of a bound proxy, returned beside its handle. It runs only
/// while its owner drives [`EgressProxyServer::serve`], so no task is left
/// detached on a runtime: a panic in the loop reaches the owner's thread, and
/// the loop joins every connection it starts and logs one that panicked.
pub struct EgressProxyServer {
    listener: TcpListener,
    policy: Arc<EgressPolicy>,
    secrets: Arc<ProxySecretStore>,
    audit: EgressAuditLog,
    auth_token: Option<Arc<String>>,
    semaphore: Arc<Semaphore>,
    shutdown_rx: oneshot::Receiver<()>,
    allow_loopback_for_test: bool,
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
        } = self;
        let mut connections = tokio::task::JoinSet::new();
        loop {
            tokio::select! {
                _ = &mut shutdown_rx => break,
                Some(joined) = connections.join_next(), if !connections.is_empty() => {
                    if let Err(error) = joined {
                        if error.is_panic() {
                            log::error!(target: "isolation", "an egress proxy connection panicked: {error}");
                        }
                    }
                }
                accepted = listener.accept() => {
                    let Ok((stream, _peer)) = accepted else { break };
                    let Ok(permit) = Arc::clone(&semaphore).try_acquire_owned() else {
                        drop(stream);
                        continue;
                    };
                    let policy = Arc::clone(&policy);
                    let secrets = Arc::clone(&secrets);
                    let audit = audit.clone();
                    let auth = auth_token.clone();
                    connections.spawn(async move {
                        let _permit = permit;
                        let _ = handle_client(stream, policy, secrets, audit, auth, allow_loopback_for_test).await;
                    });
                }
            }
        }
    }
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
        listener,
        policy: Arc::new(policy),
        secrets: Arc::new(secrets),
        audit: audit.clone(),
        auth_token: auth_token.map(Arc::new),
        semaphore: Arc::new(Semaphore::new(MAX_CONCURRENT_PROXY_CONNS)),
        shutdown_rx,
        allow_loopback_for_test,
    };
    let handle = EgressProxyHandle {
        addr,
        audit,
        shutdown_tx: Some(shutdown_tx),
    };
    Ok((handle, server))
}

fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

async fn write_error_response(
    stream: &mut TcpStream,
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
async fn read_bounded_line(
    reader: &mut BufReader<TcpStream>,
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

/// Parses a single HTTP header line strictly, rejecting lines without `:` or
/// with empty names, ASCII whitespace, or control characters in the header name.
fn parse_header_line(line: &str) -> Result<(&str, &str), &'static str> {
    let Some((name, val)) = line.split_once(':') else {
        return Err("malformed HTTP header line (missing ':')");
    };
    if name.is_empty()
        || name
            .bytes()
            .any(|b| b.is_ascii_whitespace() || b.is_ascii_control())
    {
        return Err("malformed HTTP header name");
    }
    Ok((name, val))
}

fn validate_header_lines(head_lines: &[String]) -> Result<(), &'static str> {
    for line in head_lines.iter().skip(1) {
        parse_header_line(line)?;
    }
    Ok(())
}

/// Formats a canonical HTTP `Host` header value from a host, scheme, and optional
/// port, wrapping bare IPv6 literal hosts in brackets and omitting default ports.
fn format_host_header_parts(host: &str, scheme: &str, port: Option<u16>) -> String {
    let raw_host = host.trim().trim_end_matches('.');
    let formatted_host =
        if raw_host.contains(':') && !(raw_host.starts_with('[') && raw_host.ends_with(']')) {
            format!("[{raw_host}]")
        } else {
            raw_host.to_owned()
        };
    let is_default_port = matches!(
        (scheme.to_ascii_lowercase().as_str(), port),
        ("http", Some(80)) | ("https", Some(443)) | (_, None)
    );
    if is_default_port {
        formatted_host
    } else {
        format!("{formatted_host}:{}", port.unwrap_or_default())
    }
}

fn format_host_header(parsed_url: &Url) -> String {
    format_host_header_parts(
        parsed_url.host_str().unwrap_or_default(),
        parsed_url.scheme(),
        parsed_url.port(),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestBodyFraming {
    None,
    ContentLength(u64),
    Chunked,
}

/// Determines the single-request HTTP/1.1 body framing from validated request
/// headers, rejecting conflicting `Transfer-Encoding` + `Content-Length`,
/// conflicting/invalid `Content-Length` values, or unsupported transfer codings.
fn parse_request_body_framing(head_lines: &[String]) -> Result<RequestBodyFraming, &'static str> {
    let mut content_length: Option<u64> = None;
    let mut saw_transfer_encoding = false;
    let mut transfer_codings: Vec<String> = Vec::new();

    for line in head_lines.iter().skip(1) {
        let (name, val) = parse_header_line(line)?;
        let trimmed_name = name.trim();
        if trimmed_name.eq_ignore_ascii_case("transfer-encoding") {
            saw_transfer_encoding = true;
            for coding in val.split(',') {
                let c = coding.trim();
                if !c.is_empty() {
                    transfer_codings.push(c.to_ascii_lowercase());
                }
            }
        } else if trimmed_name.eq_ignore_ascii_case("content-length") {
            for part in val.split(',') {
                let trimmed = part.trim();
                if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
                    return Err("invalid Content-Length header");
                }
                let parsed = trimmed
                    .parse::<u64>()
                    .map_err(|_| "Content-Length overflow")?;
                if let Some(prev) = content_length {
                    if prev != parsed {
                        return Err("conflicting Content-Length headers");
                    }
                } else {
                    content_length = Some(parsed);
                }
            }
        }
    }

    if saw_transfer_encoding {
        if content_length.is_some() {
            return Err("ambiguous request with both Transfer-Encoding and Content-Length");
        }
        if transfer_codings.last().map(String::as_str) != Some("chunked") {
            return Err("unsupported Transfer-Encoding (must end with chunked)");
        }
        return Ok(RequestBodyFraming::Chunked);
    }

    match content_length {
        Some(n) if n > 0 => Ok(RequestBodyFraming::ContentLength(n)),
        _ => Ok(RequestBodyFraming::None),
    }
}

/// Forwards a single `Transfer-Encoding: chunked` request body from `reader`
/// (consuming any buffered bytes first) to `upstream`, stopping immediately
/// after the terminal `0`-length chunk and its trailers so pipelined requests
/// are never forwarded.
async fn forward_chunked_body(
    reader: &mut BufReader<TcpStream>,
    upstream: &mut TcpStream,
) -> Result<(), String> {
    const MAX_CHUNK_LINE_BYTES: usize = 8 * 1024;
    let mut total_trailer_bytes = 0usize;

    loop {
        let Some((size_line, _)) = read_bounded_line(reader, MAX_CHUNK_LINE_BYTES).await? else {
            return Err("unexpected EOF while reading chunk size".into());
        };
        let size_token = size_line
            .trim_end_matches(&['\r', '\n'][..])
            .split(';')
            .next()
            .unwrap_or_default()
            .trim();
        if size_token.is_empty() || !size_token.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err("invalid chunk size in Transfer-Encoding: chunked body".into());
        }
        let chunk_size = u64::from_str_radix(size_token, 16)
            .map_err(|_| "chunk size overflow in chunked body".to_owned())?;

        upstream
            .write_all(size_line.as_bytes())
            .await
            .map_err(|e| format!("upstream chunk size write error: {e}"))?;

        if chunk_size == 0 {
            loop {
                let remaining = MAX_REQUEST_HEAD_BYTES.saturating_sub(total_trailer_bytes);
                if remaining == 0 {
                    return Err("chunked trailers exceed 64 KiB cap".into());
                }
                let Some((trailer, n)) = read_bounded_line(reader, remaining).await? else {
                    return Err("unexpected EOF while reading chunked trailers".into());
                };
                total_trailer_bytes += n;
                upstream
                    .write_all(trailer.as_bytes())
                    .await
                    .map_err(|e| format!("upstream chunk trailer write error: {e}"))?;
                if trailer == "\r\n" || trailer == "\n" {
                    return Ok(());
                }
            }
        }

        let mut chunk_reader = (&mut *reader).take(chunk_size);
        let copied = tokio::io::copy(&mut chunk_reader, upstream)
            .await
            .map_err(|e| format!("upstream chunk payload write error: {e}"))?;
        if copied < chunk_size {
            return Err("unexpected EOF while forwarding chunk payload".into());
        }

        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .await
            .map_err(|e| format!("unexpected EOF reading chunk CRLF: {e}"))?;
        if crlf != *b"\r\n" {
            return Err("malformed chunk terminator (expected CRLF)".into());
        }
        upstream
            .write_all(&crlf)
            .await
            .map_err(|e| format!("upstream chunk CRLF write error: {e}"))?;
    }
}

fn check_proxy_authorization(head_lines: &[String], expected_token: Option<&str>) -> bool {
    let Some(expected) = expected_token else {
        return true;
    };
    for line in head_lines.iter().skip(1) {
        if let Ok((name, val)) = parse_header_line(line) {
            if name.eq_ignore_ascii_case("proxy-authorization") {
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

async fn handle_client(
    stream: TcpStream,
    policy: Arc<EgressPolicy>,
    secrets: Arc<ProxySecretStore>,
    audit: EgressAuditLog,
    auth_token: Option<Arc<String>>,
    allow_loopback_for_test: bool,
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

    if let Err(reason) = validate_header_lines(&head_lines) {
        audit.record(EgressAuditEntry {
            timestamp_secs: now_secs(),
            method,
            target_host: String::new(),
            target_origin: String::new(),
            decision: EgressDecision::BlockedInvalidTarget,
            credential_injected: false,
            detail: reason.into(),
        });
        let _ = write_error_response(reader.get_mut(), 400, "Bad Request", reason).await;
        return Ok(());
    }

    if !check_proxy_authorization(&head_lines, auth_token.as_deref().map(String::as_str)) {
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
            reader.get_mut(),
            407,
            "Proxy Authentication Required",
            "Proxy authentication required",
        )
        .await;
        return Ok(());
    }

    if method.eq_ignore_ascii_case("CONNECT") {
        let mut client = reader.into_inner();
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
            let _ = write_error_response(reader.get_mut(), 400, "Bad Request", "Invalid proxy URL")
                .await;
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
            reader.get_mut(),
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
                    reader.get_mut(),
                    403,
                    "Forbidden",
                    "Blocked by Waylode egress policy",
                )
                .await;
                return Ok(());
            }
        };

    let body_framing = match parse_request_body_framing(&head_lines) {
        Ok(framing) => framing,
        Err(reason) => {
            audit.record(EgressAuditEntry {
                timestamp_secs: now_secs(),
                method,
                target_host: host,
                target_origin: origin,
                decision: EgressDecision::BlockedInvalidTarget,
                credential_injected: false,
                detail: reason.into(),
            });
            let _ = write_error_response(reader.get_mut(), 400, "Bad Request", reason).await;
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
    let canonical_host = format_host_header(&parsed_url);
    let mut outbound_req = format!("{method} {path_and_query} {version}\r\n");
    outbound_req.push_str(&format!("Host: {canonical_host}\r\n"));

    let injected_names: Vec<String> = injected_headers
        .iter()
        .map(|(k, _)| k.trim().to_ascii_lowercase())
        .collect();
    for header in head_lines.iter().skip(1) {
        let Ok((raw_name, val)) = parse_header_line(header) else {
            let _ = write_error_response(
                reader.get_mut(),
                400,
                "Bad Request",
                "malformed HTTP header line",
            )
            .await;
            return Ok(());
        };
        let lower_name = raw_name.trim().to_ascii_lowercase();
        if matches!(
            lower_name.as_str(),
            "host"
                | "connection"
                | "keep-alive"
                | "proxy-connection"
                | "proxy-authorization"
                | "upgrade"
        ) || injected_names.contains(&lower_name)
        {
            continue;
        }
        outbound_req.push_str(&format!("{}:{val}\r\n", raw_name.trim()));
    }
    outbound_req.push_str("Connection: close\r\n");
    for (name, val) in &injected_headers {
        outbound_req.push_str(&format!("{name}: {val}\r\n"));
    }
    outbound_req.push_str("\r\n");

    upstream
        .write_all(outbound_req.as_bytes())
        .await
        .map_err(|e| format!("upstream write error: {e}"))?;

    match body_framing {
        RequestBodyFraming::None => {}
        RequestBodyFraming::ContentLength(len) => {
            let mut limited = (&mut reader).take(len);
            let copied = tokio::io::copy(&mut limited, &mut upstream)
                .await
                .map_err(|e| format!("upstream body write error: {e}"))?;
            if copied < len {
                return Err("client closed before sending declared Content-Length body".into());
            }
        }
        RequestBodyFraming::Chunked => {
            forward_chunked_body(&mut reader, &mut upstream).await?;
        }
    }

    upstream
        .shutdown()
        .await
        .map_err(|e| format!("upstream shutdown error: {e}"))?;

    let mut client = reader.into_inner();
    let _ = tokio::io::copy(&mut upstream, &mut client).await;
    let _ = client.shutdown().await;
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
    fn canonical_host_header_formats_default_ports_and_brackets_ipv6() {
        assert_eq!(
            format_host_header_parts("api.example.com.", "http", None),
            "api.example.com"
        );
        assert_eq!(
            format_host_header_parts("api.example.com", "http", Some(80)),
            "api.example.com"
        );
        assert_eq!(
            format_host_header_parts("api.example.com", "http", Some(8080)),
            "api.example.com:8080"
        );
        assert_eq!(format_host_header_parts("::1", "http", None), "[::1]");
        assert_eq!(
            format_host_header_parts("::1", "http", Some(8080)),
            "[::1]:8080"
        );
        assert_eq!(
            format_host_header_parts("[::1]", "http", Some(8080)),
            "[::1]:8080"
        );
    }

    #[test]
    fn check_proxy_authorization_rejects_padded_header_names() {
        let leading_space = vec![
            "GET http://127.0.0.1:8080/ HTTP/1.1".to_owned(),
            " Proxy-Authorization: Bearer tok".to_owned(),
        ];
        let trailing_space = vec![
            "GET http://127.0.0.1:8080/ HTTP/1.1".to_owned(),
            "Proxy-Authorization : Bearer tok".to_owned(),
        ];
        let valid = vec![
            "GET http://127.0.0.1:8080/ HTTP/1.1".to_owned(),
            "Proxy-Authorization: Bearer tok".to_owned(),
        ];
        assert!(!check_proxy_authorization(&leading_space, Some("tok")));
        assert!(!check_proxy_authorization(&trailing_space, Some("tok")));
        assert!(check_proxy_authorization(&valid, Some("tok")));
    }

    #[tokio::test]
    async fn proxy_rewrites_spoofed_host_strips_hop_headers_and_rejects_malformed_headers() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        let upstream_task = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = Vec::new();
            sock.read_to_end(&mut buf).await.unwrap();
            let req_str = String::from_utf8_lossy(&buf).into_owned();
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                req_str.len(),
                req_str
            );
            sock.write_all(resp.as_bytes()).await.unwrap();
        });

        let policy = EgressPolicy {
            mode: EgressMode::Allowlist,
            allowed_domains: vec!["127.0.0.1".into()],
            deny_raw_ips: true,
            inject_credential_origins: vec![format!("http://127.0.0.1:{port}")],
            credential_bindings: vec![CredentialBinding {
                env_var: "API_KEY".into(),
                allowed_origins: vec![format!("http://127.0.0.1:{port}")],
                header_name: "x-api-key".into(),
                header_prefix: None,
            }],
        };
        let mut secrets = ProxySecretStore::default();
        secrets
            .secrets_by_env
            .insert("API_KEY".into(), "top-secret-val".into());

        let proxy = start_egress_proxy_for_test(policy, secrets, Some("ses-tok".into()))
            .await
            .unwrap();

        // 1. Padded Proxy-Authorization and colonless headers return 400 Bad Request.
        for bad_header in [
            " Proxy-Authorization: Bearer ses-tok",
            "Proxy-Authorization : Bearer ses-tok",
            "MalformedHeaderWithoutColon",
        ] {
            let mut c = TcpStream::connect(proxy.addr).await.unwrap();
            let req = format!(
                "GET http://127.0.0.1:{port}/v1/test HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{bad_header}\r\n\r\n"
            );
            c.write_all(req.as_bytes()).await.unwrap();
            let mut resp = String::new();
            c.read_to_string(&mut resp).await.unwrap();
            assert!(
                resp.starts_with("HTTP/1.1 400"),
                "expected 400 for '{bad_header}', got: {resp}"
            );
        }

        // 2. Spoofed Host and Connection: keep-alive / hop-by-hop headers are normalized.
        let mut c = TcpStream::connect(proxy.addr).await.unwrap();
        let req = format!(
            "GET http://127.0.0.1:{port}/v1/test HTTP/1.1\r\n\
             Host: evil.attacker.example\r\n\
             Proxy-Authorization: Bearer ses-tok\r\n\
             Connection: keep-alive\r\n\
             Keep-Alive: timeout=30\r\n\
             Proxy-Connection: keep-alive\r\n\
             Upgrade: h2c\r\n\
             X-Custom: keep-me\r\n\r\n"
        );
        c.write_all(req.as_bytes()).await.unwrap();
        let mut resp = String::new();
        c.read_to_string(&mut resp).await.unwrap();
        assert!(resp.starts_with("HTTP/1.1 200"), "resp={resp}");
        assert!(
            resp.contains(&format!("Host: 127.0.0.1:{port}\r\n")),
            "expected canonical Host header, resp={resp}"
        );
        assert!(
            !resp.contains("evil.attacker.example"),
            "spoofed Host leaked: {resp}"
        );
        assert!(
            resp.contains("Connection: close\r\n"),
            "expected Connection: close, resp={resp}"
        );
        assert!(
            !resp.to_ascii_lowercase().contains("keep-alive"),
            "keep-alive leaked: {resp}"
        );
        assert!(
            !resp.to_ascii_lowercase().contains("proxy-connection"),
            "proxy-connection leaked: {resp}"
        );
        assert!(
            !resp.to_ascii_lowercase().contains("upgrade:"),
            "upgrade leaked: {resp}"
        );
        assert!(!resp.contains("ses-tok"), "proxy auth token leaked: {resp}");
        assert!(
            resp.contains("X-Custom: keep-me\r\n"),
            "custom header dropped: {resp}"
        );
        assert!(
            resp.contains("x-api-key: top-secret-val\r\n"),
            "injected credential missing: {resp}"
        );

        upstream_task.await.unwrap();
        proxy.shutdown();
    }

    #[tokio::test]
    async fn proxy_blocks_pipelined_requests_and_preserves_content_length_and_chunked_bodies() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();

        // Accept 3 connections (GET pipelined, POST Content-Length pipelined, PUT chunked pipelined).
        let upstream_task = tokio::spawn(async move {
            let mut captured = Vec::new();
            for _ in 0..3 {
                let (mut sock, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                sock.read_to_end(&mut buf).await.unwrap();
                let req_str = String::from_utf8_lossy(&buf).into_owned();
                captured.push(req_str.clone());
                let resp = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    req_str.len(),
                    req_str
                );
                sock.write_all(resp.as_bytes()).await.unwrap();
            }
            captured
        });

        let policy = EgressPolicy {
            mode: EgressMode::Allowlist,
            allowed_domains: vec!["127.0.0.1".into()],
            deny_raw_ips: true,
            ..Default::default()
        };
        let proxy = start_egress_proxy_for_test(policy, ProxySecretStore::default(), None)
            .await
            .unwrap();

        // 1. Pipelined GET: second request on same connection must never reach upstream.
        {
            let mut c = TcpStream::connect(proxy.addr).await.unwrap();
            let pipelined = format!(
                "GET http://127.0.0.1:{port}/first HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: keep-alive\r\n\r\n\
                 GET http://127.0.0.1:{port}/smuggled-second HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
            );
            c.write_all(pipelined.as_bytes()).await.unwrap();
            let mut resp = String::new();
            c.read_to_string(&mut resp).await.unwrap();
            assert!(resp.contains("GET /first HTTP/1.1"), "resp={resp}");
            assert!(
                !resp.contains("smuggled-second"),
                "pipelined GET leaked to upstream: {resp}"
            );
        }

        // 2. POST with Content-Length buffered in BufReader + pipelined tail.
        {
            let mut c = TcpStream::connect(proxy.addr).await.unwrap();
            let body = "hello world";
            let req = format!(
                "POST http://127.0.0.1:{port}/upload HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nContent-Length: {}\r\nConnection: keep-alive\r\n\r\n{}\
                 GET http://127.0.0.1:{port}/smuggled-after-post HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n",
                body.len(),
                body
            );
            c.write_all(req.as_bytes()).await.unwrap();
            let mut resp = String::new();
            c.read_to_string(&mut resp).await.unwrap();
            assert!(resp.ends_with("hello world"), "resp={resp}");
            assert!(
                !resp.contains("smuggled-after-post"),
                "pipelined request after POST leaked: {resp}"
            );
        }

        // 3. PUT with Transfer-Encoding: chunked buffered in BufReader + pipelined tail.
        {
            let mut c = TcpStream::connect(proxy.addr).await.unwrap();
            let req = format!(
                "PUT http://127.0.0.1:{port}/chunked HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nTransfer-Encoding: chunked\r\nConnection: keep-alive\r\n\r\n\
                 5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n\
                 GET http://127.0.0.1:{port}/smuggled-after-chunked HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n\r\n"
            );
            c.write_all(req.as_bytes()).await.unwrap();
            let mut resp = String::new();
            c.read_to_string(&mut resp).await.unwrap();
            assert!(
                resp.contains("5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n"),
                "chunked body was not preserved: {resp}"
            );
            assert!(
                !resp.contains("smuggled-after-chunked"),
                "pipelined request after chunked PUT leaked: {resp}"
            );
        }

        let captured = upstream_task.await.unwrap();
        assert_eq!(captured.len(), 3);
        for req in &captured {
            assert!(
                !req.contains("smuggled"),
                "smuggled bytes reached upstream: {req}"
            );
        }
        proxy.shutdown();
    }
}
