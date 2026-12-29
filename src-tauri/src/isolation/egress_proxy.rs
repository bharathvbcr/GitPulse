// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
//! - A forwarded plain HTTP request names the checked address in `Host`, whatever the
//!   client wrote there.
//! - Every decision is recorded in a bounded ring buffer (`EgressAuditLog`) with
//!   secrets redacted.

use crate::isolation::policy::{EgressMode, EgressPolicy};
use base64::Engine as _;
use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
#[cfg(unix)]
use std::path::PathBuf;
#[cfg(unix)]
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::{oneshot, Semaphore};
use url::Url;

#[cfg(unix)]
static UNIX_PROXY_DIR_SEQ: AtomicU64 = AtomicU64::new(1);

pub const DEFAULT_AUDIT_CAPACITY: usize = 1024;
const MAX_REQUEST_HEAD_BYTES: usize = 64 * 1024;
const MAX_CONCURRENT_PROXY_CONNS: usize = 128;
const PROXY_HEAD_TIMEOUT: Duration = Duration::from_secs(15);
/// The longest chunk-size line, extensions included.
const MAX_CHUNK_LINE_BYTES: usize = 8 * 1024;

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

/// Holds the text of an audit entry to a size the terminal host can send. Part of
/// it comes from the sandbox or from a signer's stderr, which can be any length.
pub(crate) fn clip_audit_text<const N: usize>(texts: [&mut String; N]) {
    const MAX_BYTES: usize = 2048;
    for text in texts {
        if text.len() > MAX_BYTES {
            let end = (0..=MAX_BYTES).rfind(|&at| text.is_char_boundary(at));
            text.truncate(end.unwrap_or(0));
            text.push('…');
        }
    }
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

    pub fn record(&self, mut entry: EgressAuditEntry) {
        clip_audit_text([
            &mut entry.method,
            &mut entry.target_host,
            &mut entry.target_origin,
            &mut entry.detail,
        ]);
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

/// Running Tokio Unix-socket egress proxy handle for Linux `bwrap --unshare-net`
/// sessions. Shuts down cleanly and removes its per-session `0700` host runtime
/// directory on [`EgressProxyUnixHandle::shutdown`] or drop.
#[cfg(unix)]
pub struct EgressProxyUnixHandle {
    pub socket_path: PathBuf,
    pub socket_dir: PathBuf,
    pub audit: EgressAuditLog,
    shutdown_tx: Option<oneshot::Sender<()>>,
}

#[cfg(unix)]
impl EgressProxyUnixHandle {
    /// Signals the Unix proxy accept loop to stop and removes the host socket
    /// file and its per-session `0700` directory.
    pub fn shutdown(mut self) {
        self.stop_and_cleanup();
    }

    fn stop_and_cleanup(&mut self) {
        if let Some(tx) = self.shutdown_tx.take() {
            let _ = tx.send(());
        }
        let _ = std::fs::remove_file(&self.socket_path);
        let _ = std::fs::remove_dir_all(&self.socket_dir);
    }
}

#[cfg(unix)]
impl Drop for EgressProxyUnixHandle {
    fn drop(&mut self) {
        self.stop_and_cleanup();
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
                        connections.spawn(async move {
                            let _permit = permit;
                            let _ = handle_client(stream, policy, secrets, audit, auth, allow_loopback_for_test).await;
                        });
                    }
                }
            },
            #[cfg(unix)]
            ProxyListener::Unix(unix_listener) => {
                // SAFETY: geteuid has no preconditions and cannot fail.
                let expected_uid = unsafe { libc::geteuid() };
                loop {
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
                            let same_user = stream
                                .peer_cred()
                                .map(|cred| cred.uid() == expected_uid)
                                .unwrap_or(false);
                            if !same_user {
                                drop(stream);
                                continue;
                            }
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
    }
}

/// Allocates a unique per-session host runtime directory path short enough to
/// stay well within `sun_path` limits for `egress.sock`.
#[cfg(unix)]
fn allocate_unix_proxy_dir() -> PathBuf {
    let seq = UNIX_PROXY_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
    let mut rand_bytes = [0u8; 6];
    let _ = getrandom::fill(&mut rand_bytes);
    let mut rand_hex = String::with_capacity(12);
    for b in rand_bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut rand_hex, "{b:02x}");
    }
    let dir_name = format!("wl-ep-{}-{seq}-{rand_hex}", std::process::id());
    let base = std::env::temp_dir()
        .canonicalize()
        .unwrap_or_else(|_| std::env::temp_dir());
    let candidate = base.join(&dir_name);
    let candidate_sock = candidate.join("egress.sock");
    if candidate_sock.as_os_str().len() <= crate::local_socket::max_path_bytes() {
        candidate
    } else {
        let fallback_base = PathBuf::from("/tmp")
            .canonicalize()
            .unwrap_or_else(|_| PathBuf::from("/tmp"));
        fallback_base.join(&dir_name)
    }
}

/// Binds the async HTTP/CONNECT egress proxy on a per-session `0700` host
/// runtime directory Unix domain socket (`egress.sock`), sharing `audit` and
/// optional per-session `auth_token`. Reuses the exact same `Proxy-Authorization`,
/// domain allowlist, resolved-IP SSRF guard, credential injection, and
/// `EgressAuditLog` pipeline as the TCP listener.
#[cfg(unix)]
pub async fn start_egress_proxy_unix_with_audit(
    policy: EgressPolicy,
    secrets: ProxySecretStore,
    audit: EgressAuditLog,
    auth_token: Option<String>,
) -> Result<(EgressProxyUnixHandle, EgressProxyServer), String> {
    start_egress_proxy_unix_inner(policy, secrets, audit, auth_token, None, false).await
}

#[cfg(unix)]
pub(crate) async fn start_egress_proxy_unix_inner(
    policy: EgressPolicy,
    secrets: ProxySecretStore,
    audit: EgressAuditLog,
    auth_token: Option<String>,
    socket_dir: Option<PathBuf>,
    allow_loopback_for_test: bool,
) -> Result<(EgressProxyUnixHandle, EgressProxyServer), String> {
    let dir = match socket_dir {
        Some(d) => d,
        None => allocate_unix_proxy_dir(),
    };
    let socket_path = dir.join("egress.sock");
    let std_listener =
        crate::local_socket::bind_private(&socket_path, "egress proxy bridge socket")?;
    let listener = tokio::net::UnixListener::from_std(std_listener).map_err(|e| {
        let _ = std::fs::remove_file(&socket_path);
        let _ = std::fs::remove_dir_all(&dir);
        format!("failed to adopt Unix egress proxy listener: {e}")
    })?;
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
    };
    let handle = EgressProxyUnixHandle {
        socket_path,
        socket_dir: dir,
        audit,
        shutdown_tx: Some(shutdown_tx),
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

/// `line` without the one line end it was read up to. Anything more in front of it is
/// left for [`unclear_head`] to refuse.
fn without_line_end(line: &str) -> &str {
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// Why a request head could be read in more than one way, if it could: a CR that ends
/// no line, which some readers take for a line end, or a header line without a colon.
fn unclear_head(head_lines: &[String]) -> Option<&'static str> {
    if head_lines.iter().any(|line| line.contains('\r')) {
        return Some("stray CR in the request head");
    }
    head_lines
        .iter()
        .skip(1)
        .any(|line| !line.contains(':'))
        .then_some("header line without a colon")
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

/// How long one request's body is, by its own headers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RequestBody {
    Length(u64),
    Chunked,
}

/// Reads the body framing from a request head. What the proxy and the destination
/// could read differently is refused: two lengths, a length beside a transfer coding,
/// a coding other than `chunked`, or one of those names padded with space, which some
/// readers take for a continuation of the line above.
fn request_body(head_lines: &[String]) -> Result<RequestBody, &'static str> {
    let mut length: Option<u64> = None;
    let mut chunked = false;
    for line in head_lines.iter().skip(1) {
        let Some((name, value)) = line.split_once(':') else {
            continue;
        };
        let (spelled, value) = (name, value.trim());
        let name = spelled.trim();
        let framing = name.eq_ignore_ascii_case("content-length")
            || name.eq_ignore_ascii_case("transfer-encoding");
        if framing && spelled != name {
            return Err("padded or folded length header");
        }
        if name.eq_ignore_ascii_case("content-length") {
            let digits = !value.is_empty() && value.bytes().all(|b| b.is_ascii_digit());
            let parsed = value.parse::<u64>().ok().filter(|_| digits);
            let Some(parsed) = parsed.filter(|n| length.is_none_or(|seen| seen == *n)) else {
                return Err("invalid Content-Length");
            };
            length = Some(parsed);
        } else if name.eq_ignore_ascii_case("transfer-encoding") {
            if chunked || !value.eq_ignore_ascii_case("chunked") {
                return Err("unsupported Transfer-Encoding");
            }
            chunked = true;
        }
    }
    match (chunked, length) {
        (true, Some(_)) => Err("both Content-Length and Transfer-Encoding"),
        (true, None) => Ok(RequestBody::Chunked),
        (false, length) => Ok(RequestBody::Length(length.unwrap_or(0))),
    }
}

/// Copies exactly one request body to `to`, and nothing after it. Chunk extensions
/// and trailers are dropped: a trailer could name the proxy's own credential.
async fn forward_request_body<R, W>(
    from: &mut BufReader<R>,
    to: &mut W,
    body: RequestBody,
) -> Result<(), String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    async fn exactly<R, W>(from: &mut BufReader<R>, to: &mut W, n: u64) -> Result<(), String>
    where
        R: AsyncRead + Unpin,
        W: AsyncWrite + Unpin,
    {
        let copied = tokio::io::copy_buf(&mut from.take(n), to)
            .await
            .map_err(|e| format!("request body: {e}"))?;
        (copied == n)
            .then_some(())
            .ok_or_else(|| "request body ended early".to_owned())
    }
    let write_failed = |e: std::io::Error| format!("upstream write error: {e}");
    match body {
        RequestBody::Length(n) => exactly(from, to, n).await?,
        RequestBody::Chunked => loop {
            let (line, _) = read_bounded_line(from, MAX_CHUNK_LINE_BYTES)
                .await?
                .ok_or("request body ended early")?;
            let size = line.split(';').next().unwrap_or_default().trim();
            let hex = !size.is_empty() && size.bytes().all(|b| b.is_ascii_hexdigit());
            let size = u64::from_str_radix(size, 16)
                .ok()
                .filter(|_| hex)
                .ok_or("invalid chunk size")?;
            if size == 0 {
                let mut left = MAX_REQUEST_HEAD_BYTES;
                loop {
                    let (line, n) = read_bounded_line(from, left)
                        .await?
                        .ok_or("request body ended early")?;
                    left -= n;
                    if line == "\r\n" || line == "\n" {
                        break;
                    }
                }
                to.write_all(b"0\r\n\r\n").await.map_err(write_failed)?;
                break;
            }
            to.write_all(format!("{size:x}\r\n").as_bytes())
                .await
                .map_err(write_failed)?;
            exactly(from, to, size).await?;
            let (end, _) = read_bounded_line(from, 2)
                .await?
                .ok_or("request body ended early")?;
            if end != "\r\n" && end != "\n" {
                return Err("chunk is longer than its size".into());
            }
            to.write_all(b"\r\n").await.map_err(write_failed)?;
        },
    }
    to.flush().await.map_err(write_failed)
}

/// Copies one response head to `to` and says whether it switched protocols.
/// Interim answers (`100`, `103`) pass through.
async fn forward_upgrade_answer<R, W>(from: &mut BufReader<R>, to: &mut W) -> Result<bool, String>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin,
{
    let mut left = MAX_REQUEST_HEAD_BYTES;
    loop {
        let mut status = String::new();
        loop {
            let Some((line, n)) = read_bounded_line(from, left).await? else {
                return Ok(false);
            };
            left -= n;
            to.write_all(line.as_bytes())
                .await
                .map_err(|e| format!("client write error: {e}"))?;
            if status.is_empty() {
                status = line.split_whitespace().nth(1).unwrap_or("0").to_owned();
            } else if line == "\r\n" || line == "\n" {
                break;
            }
        }
        if status == "101" || !status.starts_with('1') {
            return Ok(status == "101");
        }
    }
}

/// The request head sent to the destination: what the client sent for `url`, without
/// what was meant for the proxy, and with the credentials bound to that address. `Host`
/// is always that address, as [`canonical_origin`] spells it for the bindings.
fn forwarded_head(
    method: &str,
    url: &Url,
    version: &str,
    headers: &[String],
    upgrade: bool,
    injected: &[(String, String)],
) -> String {
    let path_and_query = match url.query() {
        Some(q) => format!("{}?{q}", url.path()),
        None => url.path().to_owned(),
    };
    let mut head = format!("{method} {path_and_query} {version}\r\n");

    let injected_names: Vec<String> = injected
        .iter()
        .map(|(k, _)| k.to_ascii_lowercase())
        .collect();
    for header in headers {
        // A lone CR is not a line end here, so it may not be one for the destination.
        let header = header.replace('\r', " ");
        if let Some((name, _)) = header.split_once(':') {
            let trimmed_name = name.trim();
            if trimmed_name.eq_ignore_ascii_case("host")
                || trimmed_name.eq_ignore_ascii_case("proxy-connection")
                || trimmed_name.eq_ignore_ascii_case("proxy-authorization")
                || trimmed_name.eq_ignore_ascii_case("connection")
                || trimmed_name.eq_ignore_ascii_case("keep-alive")
            {
                continue;
            }
            if injected_names.contains(&trimmed_name.to_ascii_lowercase()) {
                continue;
            }
        }
        head.push_str(&header);
        head.push_str("\r\n");
    }
    let origin = canonical_origin(url.as_str()).unwrap_or_default();
    let address = origin.split_once("://").map_or("", |(_, address)| address);
    head.push_str(&format!("Host: {address}\r\n"));
    // One request per connection. The next one would carry this proxy's credential in
    // a head that is never read here, and might be meant for another destination.
    head.push_str(if upgrade {
        "Connection: Upgrade\r\n"
    } else {
        "Connection: close\r\n"
    });
    for (name, val) in injected {
        head.push_str(&format!("{name}: {val}\r\n"));
    }
    head.push_str("\r\n");
    head
}

async fn handle_client<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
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
                    head_lines.push(without_line_end(&line).to_owned());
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

    // What arrived in the same read as the head: the start of a request body, or of
    // a tunnel's traffic. It is no longer in the socket, so it is forwarded by hand.
    let early = reader.buffer().to_vec();
    let mut client = reader.into_inner();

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
            &mut client,
            407,
            "Proxy Authentication Required",
            "Proxy authentication required",
        )
        .await;
        return Ok(());
    }

    if let Some(detail) = unclear_head(&head_lines) {
        audit.record(EgressAuditEntry {
            timestamp_secs: now_secs(),
            method,
            target_host: String::new(),
            target_origin: String::new(),
            decision: EgressDecision::BlockedInvalidTarget,
            credential_injected: false,
            detail: detail.into(),
        });
        let _ = write_error_response(&mut client, 400, "Bad Request", detail).await;
        return Ok(());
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
        upstream
            .write_all(&early)
            .await
            .map_err(|e| format!("upstream write error: {e}"))?;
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

    let body = match request_body(&head_lines) {
        Ok(body) => body,
        Err(detail) => {
            audit.record(EgressAuditEntry {
                timestamp_secs: now_secs(),
                method,
                target_host: host,
                target_origin: origin,
                decision: EgressDecision::BlockedInvalidTarget,
                credential_injected: false,
                detail: detail.into(),
            });
            let _ = write_error_response(&mut client, 400, "Bad Request", detail).await;
            return Ok(());
        }
    };
    let has_header = |wanted: &str, token: Option<&str>| {
        head_lines.iter().skip(1).any(|line| {
            line.split_once(':').is_some_and(|(name, value)| {
                name.trim().eq_ignore_ascii_case(wanted)
                    && token.is_none_or(|token| {
                        value
                            .split(',')
                            .any(|v| v.trim().eq_ignore_ascii_case(token))
                    })
            })
        })
    };
    let upgrade = has_header("upgrade", None) && has_header("connection", Some("upgrade"));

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

    let outbound_req = forwarded_head(
        &method,
        &parsed_url,
        &version,
        &head_lines[1..],
        upgrade,
        &injected_headers,
    );

    upstream
        .write_all(outbound_req.as_bytes())
        .await
        .map_err(|e| format!("upstream write error: {e}"))?;

    let (client_read, mut to_client) = tokio::io::split(client);
    let mut from_client = BufReader::new(early.as_slice().chain(client_read));
    let (from_upstream, mut to_upstream) = upstream.split();
    let mut from_upstream = BufReader::new(from_upstream);

    // Only the body the head announced goes out. After it, end of input and the start
    // of another request get the same answer: the destination is told there is no more.
    let send = async {
        let sent = forward_request_body(&mut from_client, &mut to_upstream, body).await;
        if upgrade {
            return;
        }
        if sent.is_ok() {
            let _ = from_client.fill_buf().await;
        }
        let _ = to_upstream.shutdown().await;
        // Read what is left, or closing with it unread would reset the connection
        // under the response.
        let _ = tokio::io::copy_buf(&mut from_client, &mut tokio::io::sink()).await;
    };
    if upgrade {
        send.await;
        if forward_upgrade_answer(&mut from_upstream, &mut to_client).await? {
            let _ = tokio::join!(
                async {
                    let _ = tokio::io::copy_buf(&mut from_client, &mut to_upstream).await;
                    let _ = to_upstream.shutdown().await;
                },
                async {
                    let _ = tokio::io::copy_buf(&mut from_upstream, &mut to_client).await;
                    let _ = to_client.shutdown().await;
                }
            );
            return Ok(());
        }
        let _ = to_upstream.shutdown().await;
        let _ = tokio::io::copy_buf(&mut from_upstream, &mut to_client).await;
        let _ = to_client.shutdown().await;
        return Ok(());
    }
    let receive = async {
        let _ = tokio::io::copy_buf(&mut from_upstream, &mut to_client).await;
        let _ = to_client.shutdown().await;
    };
    // The response ends the exchange; a request still being sent does not hold it open.
    tokio::pin!(send, receive);
    let mut sending = true;
    loop {
        tokio::select! {
            () = &mut receive => return Ok(()),
            () = &mut send, if sending => sending = false,
        }
    }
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
pub(crate) mod tests {
    use super::*;
    use crate::isolation::policy::CredentialBinding;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// Test-only helper that binds an egress proxy permitted to dial loopback upstreams
    /// and serves it on the caller's Tokio runtime until the handle is shut down or dropped.
    pub(crate) async fn start_egress_proxy_for_test(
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
    fn check_proxy_authorization_rejects_whitespace_padded_header_names() {
        let make_head = |auth_header: &str| {
            vec![
                "GET http://example.com/ HTTP/1.1".to_owned(),
                "Host: example.com".to_owned(),
                auth_header.to_owned(),
            ]
        };

        assert!(check_proxy_authorization(
            &make_head("Proxy-Authorization: Bearer test-marker-token"),
            Some("test-marker-token")
        ));
        assert!(check_proxy_authorization(
            &make_head("proxy-authorization: Bearer test-marker-token"),
            Some("test-marker-token")
        ));
        assert!(!check_proxy_authorization(
            &make_head("Proxy-Authorization : Bearer test-marker-token"),
            Some("test-marker-token")
        ));
        assert!(!check_proxy_authorization(
            &make_head(" Proxy-Authorization: Bearer test-marker-token"),
            Some("test-marker-token")
        ));
        assert!(!check_proxy_authorization(
            &make_head("Proxy-Authorization\t: Bearer test-marker-token"),
            Some("test-marker-token")
        ));
    }

    #[tokio::test]
    async fn proxy_rejects_malformed_auth_names_and_strips_whitespace_padded_proxy_headers() {
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream_listener.local_addr().unwrap().port();

        let echo_task = tokio::spawn(async move {
            let (mut sock, _) = upstream_listener.accept().await.unwrap();
            let mut buf = vec![0u8; 4096];
            let n = sock.read(&mut buf).await.unwrap();
            let req_str = String::from_utf8_lossy(&buf[..n]).into_owned();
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
            ..Default::default()
        };
        let proxy = start_egress_proxy_for_test(
            policy,
            ProxySecretStore::default(),
            Some("test-marker-token".into()),
        )
        .await
        .unwrap();

        // 1. Space before colon in Proxy-Authorization must be rejected with 407.
        let mut c1 = TcpStream::connect(proxy.addr).await.unwrap();
        let req1 = format!(
            "GET http://127.0.0.1:{upstream_port}/probe HTTP/1.1\r\nHost: 127.0.0.1:{upstream_port}\r\nProxy-Authorization : Bearer test-marker-token\r\nConnection: close\r\n\r\n"
        );
        c1.write_all(req1.as_bytes()).await.unwrap();
        let mut resp1 = String::new();
        c1.read_to_string(&mut resp1).await.unwrap();
        assert!(
            resp1.starts_with("HTTP/1.1 407"),
            "space before colon must fail with 407, got: {resp1}"
        );

        // 2. Leading whitespace before Proxy-Authorization must be rejected with 407.
        let mut c2 = TcpStream::connect(proxy.addr).await.unwrap();
        let req2 = format!(
            "GET http://127.0.0.1:{upstream_port}/probe HTTP/1.1\r\nHost: 127.0.0.1:{upstream_port}\r\n Proxy-Authorization: Bearer test-marker-token\r\nConnection: close\r\n\r\n"
        );
        c2.write_all(req2.as_bytes()).await.unwrap();
        let mut resp2 = String::new();
        c2.read_to_string(&mut resp2).await.unwrap();
        assert!(
            resp2.starts_with("HTTP/1.1 407"),
            "leading space must fail with 407, got: {resp2}"
        );

        // 3. Valid Proxy-Authorization alongside whitespace-padded Proxy-Authorization and
        //    Proxy-Connection headers must succeed without leaking any proxy header upstream.
        let mut c3 = TcpStream::connect(proxy.addr).await.unwrap();
        let req3 = format!(
            "GET http://127.0.0.1:{upstream_port}/probe HTTP/1.1\r\nHost: 127.0.0.1:{upstream_port}\r\nProxy-Authorization: Bearer test-marker-token\r\nProxy-Authorization : Bearer leaked-trailing-token\r\n Proxy-Authorization: Bearer leaked-leading-token\r\nProxy-Connection : keep-alive\r\n Proxy-Connection: keep-alive\r\nConnection: close\r\n\r\n"
        );
        c3.write_all(req3.as_bytes()).await.unwrap();
        let mut resp3 = String::new();
        c3.read_to_string(&mut resp3).await.unwrap();
        assert!(
            resp3.starts_with("HTTP/1.1 200 OK"),
            "valid auth request must succeed, got: {resp3}"
        );
        let resp3_lower = resp3.to_ascii_lowercase();
        assert!(
            !resp3_lower.contains("proxy-authorization"),
            "Proxy-Authorization leaked upstream: {resp3}"
        );
        assert!(
            !resp3_lower.contains("proxy-connection"),
            "Proxy-Connection leaked upstream: {resp3}"
        );
        assert!(
            !resp3.contains("test-marker-token")
                && !resp3.contains("leaked-trailing-token")
                && !resp3.contains("leaked-leading-token"),
            "proxy auth token leaked upstream: {resp3}"
        );

        let _ = echo_task.await;
        proxy.shutdown();
    }

    /// A small POST arrives in one read, so its body sat in the head reader's
    /// buffer and was dropped: the upstream waited for bytes that never came.
    #[tokio::test]
    async fn a_body_sent_with_the_request_head_reaches_the_upstream() {
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream_listener.local_addr().unwrap().port();
        let received = tokio::spawn(async move {
            let (mut sock, _) = upstream_listener.accept().await.unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            let _ = tokio::time::timeout(Duration::from_secs(10), async {
                while !got.ends_with(b"hello body") {
                    match sock.read(&mut buf).await {
                        Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                }
            })
            .await;
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            String::from_utf8_lossy(&got).into_owned()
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
        let mut client = TcpStream::connect(proxy.addr).await.unwrap();
        let request = format!(
            "POST http://127.0.0.1:{upstream_port}/ HTTP/1.1\r\nHost: 127.0.0.1:{upstream_port}\r\nContent-Length: 10\r\n\r\nhello body"
        );
        client.write_all(request.as_bytes()).await.unwrap();

        let got = received.await.unwrap();
        assert!(got.ends_with("\r\n\r\nhello body"), "{got}");
        assert_eq!(got.matches("hello body").count(), 1, "{got}");
        proxy.shutdown();
    }

    /// A destination that records what one connection sent it, answering `response`
    /// once `until` arrived, and then reading until the proxy ends the connection.
    async fn recording_upstream(
        until: &'static [u8],
        response: &'static [u8],
    ) -> (u16, tokio::task::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut got = Vec::new();
            let mut buf = [0u8; 4096];
            let mut answered = false;
            let _ = tokio::time::timeout(Duration::from_secs(10), async {
                loop {
                    match sock.read(&mut buf).await {
                        Ok(n) if n > 0 => got.extend_from_slice(&buf[..n]),
                        _ => break,
                    }
                    if !answered && got.windows(until.len()).any(|w| w == until) {
                        answered = true;
                        sock.write_all(response).await.unwrap();
                    }
                }
            })
            .await;
            String::from_utf8_lossy(&got).into_owned()
        });
        (port, seen)
    }

    async fn token_proxy() -> EgressProxyHandle {
        let policy = EgressPolicy {
            mode: EgressMode::Allowlist,
            allowed_domains: vec!["127.0.0.1".into()],
            deny_raw_ips: true,
            ..Default::default()
        };
        start_egress_proxy_for_test(
            policy,
            ProxySecretStore::default(),
            Some("test-marker-token".into()),
        )
        .await
        .unwrap()
    }

    async fn answer(client: &mut TcpStream) -> String {
        let mut got = Vec::new();
        tokio::time::timeout(Duration::from_secs(10), client.read_to_end(&mut got))
            .await
            .expect("the proxy ends the connection")
            .unwrap();
        String::from_utf8_lossy(&got).into_owned()
    }

    /// The proxy reads one head per connection, so a second request on it kept its
    /// `Proxy-Authorization` and handed the token to the destination.
    #[tokio::test]
    async fn a_later_request_on_the_connection_never_reaches_the_destination() {
        const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
        let request = |port: u16, path: &str, extra: &str, body: &str| {
            format!(
                "POST http://127.0.0.1:{port}/{path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nProxy-Authorization: Bearer test-marker-token\r\nConnection: keep-alive\r\n{extra}\r\n{body}"
            )
        };
        for (extra, body, sent_on) in [
            ("", "", "\r\n\r\n"),
            ("Content-Length: 5\r\n", "hello", "\r\n\r\nhello"),
            (
                "Transfer-Encoding: chunked\r\n",
                "5;note=x\r\nhello\r\n0\r\nProxy-Authorization: Bearer test-marker-token\r\n\r\n",
                "\r\n\r\n5\r\nhello\r\n0\r\n\r\n",
            ),
        ] {
            for pipelined in [true, false] {
                let (port, seen) = recording_upstream(sent_on.as_bytes().to_vec().leak(), OK).await;
                let proxy = token_proxy().await;
                let mut client = TcpStream::connect(proxy.addr).await.unwrap();
                let (first, second) = (
                    request(port, "one", extra, body),
                    request(port, "two", "", ""),
                );
                if pipelined {
                    client
                        .write_all(format!("{first}{second}").as_bytes())
                        .await
                        .unwrap();
                } else {
                    client.write_all(first.as_bytes()).await.unwrap();
                    let mut head = [0u8; 12];
                    client.read_exact(&mut head).await.unwrap();
                    // The proxy may already have closed the connection.
                    let _ = client.write_all(second.as_bytes()).await;
                }
                let got = seen.await.unwrap();
                assert!(got.starts_with("POST /one "), "{got}");
                assert!(got.ends_with(sent_on), "{extra:?} {pipelined}: {got}");
                assert!(!got.contains("/two"), "{extra:?} {pipelined}: {got}");
                assert!(
                    !got.contains("test-marker-token"),
                    "{extra:?} {pipelined}: {got}"
                );
                assert!(got.contains("\r\nConnection: close\r\n"), "{got}");
                assert!(!got.contains("keep-alive"), "{got}");
                let reply = answer(&mut client).await;
                assert!(reply.ends_with("ok"), "{reply}");
                proxy.shutdown();
            }
        }
    }

    #[tokio::test]
    async fn a_body_length_two_readers_could_disagree_on_is_refused() {
        for headers in [
            "Content-Length: 5\r\nContent-Length: 6\r\n",
            "Content-Length: +5\r\n",
            "Content-Length: 5\r\nTransfer-Encoding: chunked\r\n",
            "Transfer-Encoding: gzip, chunked\r\n",
            "X-Note: a\r\n Content-Length: 5\r\n",
            "Content-Length : 5\r\n",
        ] {
            let proxy = token_proxy().await;
            let mut client = TcpStream::connect(proxy.addr).await.unwrap();
            client
                .write_all(
                    format!("POST http://127.0.0.1:9/ HTTP/1.1\r\nProxy-Authorization: Bearer test-marker-token\r\n{headers}\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
            let reply = answer(&mut client).await;
            assert!(reply.starts_with("HTTP/1.1 400 "), "{headers:?}: {reply}");
            proxy.shutdown();
        }
    }

    /// Where a head ends, and what its lines are, is the same for every reader of it.
    #[tokio::test]
    async fn a_head_two_readers_could_disagree_on_is_refused() {
        for lines in [
            "\r\r\n",
            "X-Note: a\r\r\n",
            "X-Note: a\r\r\r\n",
            "X-Note: a\rX-Other: b\r\n",
            "\rX-Note: a\r\n",
            "\r\r\nGET /second HTTP/1.1\r\nHost: other.example\r\n",
            "no colon here\r\n",
            " \r\n",
            "X-Note: a\r\n continued\r\n",
        ] {
            for start in [
                "GET http://127.0.0.1:{port}/ HTTP/1.1\r\n",
                "GET http://127.0.0.1:{port}/ HTTP/1.1\r\nUpgrade: websocket\r\nConnection: Upgrade\r\n",
                "CONNECT 127.0.0.1:{port} HTTP/1.1\r\n",
            ] {
                let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
                let port = listener.local_addr().unwrap().port();
                let start = start.replace("{port}", &port.to_string());
                let proxy = token_proxy().await;
                let mut client = TcpStream::connect(proxy.addr).await.unwrap();
                client
                    .write_all(
                        format!("{start}Proxy-Authorization: Bearer test-marker-token\r\n{lines}\r\n")
                            .as_bytes(),
                    )
                    .await
                    .unwrap();
                let reply = answer(&mut client).await;
                assert!(
                    reply.starts_with("HTTP/1.1 400 "),
                    "{start:?} {lines:?}: {reply}"
                );
                let reached =
                    tokio::time::timeout(Duration::from_millis(50), listener.accept()).await;
                assert!(reached.is_err(), "{start:?} {lines:?} reached it");
                proxy.shutdown();
            }
        }
    }

    /// A request line with a CR in it is refused as well.
    #[tokio::test]
    async fn a_request_line_with_a_stray_cr_is_refused() {
        for start in [
            "GET http://127.0.0.1:9/ HTTP/1.1\r\r\n",
            "GET http://127.0.0.1:9/ HTTP/1.1\rX-Note: a\r\n",
        ] {
            let proxy = token_proxy().await;
            let mut client = TcpStream::connect(proxy.addr).await.unwrap();
            client
                .write_all(
                    format!("{start}Proxy-Authorization: Bearer test-marker-token\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
            let reply = answer(&mut client).await;
            assert!(reply.starts_with("HTTP/1.1 400 "), "{start:?}: {reply}");
            proxy.shutdown();
        }
    }

    /// An ordinary request keeps its header lines as they were written, with either
    /// line end.
    #[tokio::test]
    async fn an_ordinary_head_is_forwarded_as_it_was_written() {
        const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
        for end in ["\r\n", "\n"] {
            let (port, seen) = recording_upstream(b"\r\n\r\n", OK).await;
            let proxy = token_proxy().await;
            let mut client = TcpStream::connect(proxy.addr).await.unwrap();
            let request = [
                &format!("GET http://127.0.0.1:{port}/v1?q=a HTTP/1.1"),
                "Proxy-Authorization: Bearer test-marker-token",
                "Accept: text/html, */*;q=0.8",
                "X-Empty:",
                "X-Time: 12:30:00 ",
                "",
                "",
            ]
            .join(end);
            client.write_all(request.as_bytes()).await.unwrap();
            let got = seen.await.unwrap();
            assert_eq!(
                got,
                format!("GET /v1?q=a HTTP/1.1\r\nAccept: text/html, */*;q=0.8\r\nX-Empty:\r\nX-Time: 12:30:00 \r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"),
                "{end:?}"
            );
            assert!(answer(&mut client).await.ends_with("ok"));
            proxy.shutdown();
        }
    }

    /// A destination chooses the site by `Host`, so it names the address the policy
    /// was asked about, once, whatever the client wrote there.
    #[test]
    fn a_forwarded_request_names_the_address_that_was_checked() {
        const CLIENT_HEADERS: &[&[&str]] = &[
            &[],
            &["Host: api.example.com"],
            &["Host: other.example"],
            &["Host: other.example", "hOST: third.example"],
            &["Host : other.example", " Host: other.example"],
            &["X-Note: a\rHost: other.example"],
        ];
        for (target, expected) in [
            ("http://api.example.com/v1", "api.example.com"),
            ("http://api.example.com:80/v1", "api.example.com"),
            ("http://api.example.com:8080/v1", "api.example.com:8080"),
            ("http://someone@API.Example.com./v1", "api.example.com"),
            ("http://192.0.2.7:8080/v1", "192.0.2.7:8080"),
            ("http://[2001:DB8::1]/v1", "[2001:db8::1]"),
            ("http://[2001:db8::1]:8080/v1", "[2001:db8::1]:8080"),
        ] {
            let url = Url::parse(target).unwrap();
            for client in CLIENT_HEADERS {
                for upgrade in [false, true] {
                    let mut headers: Vec<String> =
                        client.iter().map(|line| (*line).to_owned()).collect();
                    headers.push("X-Kept: yes".to_owned());
                    let bound = [("x-api-key".to_owned(), "bound".to_owned())];
                    let head = forwarded_head("GET", &url, "HTTP/1.1", &headers, upgrade, &bound);
                    // Some servers end a line at a lone CR as well.
                    let named: Vec<&str> = head
                        .split(['\r', '\n'])
                        .filter_map(|line| line.split_once(':'))
                        .filter(|(name, _)| name.trim().eq_ignore_ascii_case("host"))
                        .map(|(_, value)| value.trim())
                        .collect();
                    assert_eq!(named, [expected], "{target} {client:?}: {head:?}");
                    assert!(head.starts_with("GET /v1 HTTP/1.1\r\n"), "{head:?}");
                    assert!(head.contains("\r\nX-Kept: yes\r\n"), "{head:?}");
                    assert!(head.contains("\r\nx-api-key: bound\r\n"), "{head:?}");
                    assert!(head.ends_with("\r\n\r\n"), "{head:?}");
                }
            }
        }
    }

    /// The same through the proxy: a credential goes out only under the name of the
    /// address it is bound to.
    #[tokio::test]
    async fn a_bound_credential_is_sent_only_under_its_own_host() {
        const OK: &[u8] = b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok";
        let (port, seen) = recording_upstream(b"\r\n\r\n", OK).await;
        let policy = EgressPolicy {
            mode: EgressMode::Allowlist,
            allowed_domains: vec!["127.0.0.1".into()],
            deny_raw_ips: true,
            credential_bindings: vec![CredentialBinding {
                env_var: "BOUND_API_KEY".into(),
                allowed_origins: vec![format!("http://127.0.0.1:{port}")],
                header_name: "x-api-key".into(),
                header_prefix: None,
            }],
            ..Default::default()
        };
        let mut secrets = ProxySecretStore::default();
        secrets
            .secrets_by_env
            .insert("BOUND_API_KEY".into(), "bound-value".into());
        let proxy = start_egress_proxy_for_test(policy, secrets, None)
            .await
            .unwrap();
        let mut client = TcpStream::connect(proxy.addr).await.unwrap();
        client
            .write_all(
                format!("GET http://127.0.0.1:{port}/ HTTP/1.1\r\nHost: other.example\r\nHost: third.example\r\n\r\n")
                    .as_bytes(),
            )
            .await
            .unwrap();
        client.shutdown().await.unwrap();
        let reply = answer(&mut client).await;
        assert!(reply.ends_with("ok"), "{reply}");
        let got = seen.await.unwrap();
        assert!(got.contains("\r\nx-api-key: bound-value\r\n"), "{got}");
        assert!(
            got.contains(&format!("\r\nHost: 127.0.0.1:{port}\r\n")),
            "{got}"
        );
        assert!(!got.contains(".example"), "{got}");
        proxy.shutdown();
    }

    /// A plain-HTTP WebSocket still opens, and only once the destination agrees.
    #[tokio::test]
    async fn an_upgraded_connection_carries_traffic_both_ways() {
        for (response, switched) in [
            (
                &b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\nserver-frame"[..],
                true,
            ),
            (
                &b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\n\r\n"[..],
                false,
            ),
        ] {
            let (port, seen) = recording_upstream(b"\r\n\r\n", response).await;
            let proxy = token_proxy().await;
            let mut client = TcpStream::connect(proxy.addr).await.unwrap();
            client
                .write_all(
                    format!("GET http://127.0.0.1:{port}/ws HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nProxy-Authorization: Bearer test-marker-token\r\nUpgrade: websocket\r\nConnection: keep-alive, Upgrade\r\n\r\n")
                        .as_bytes(),
                )
                .await
                .unwrap();
            let mut status = [0u8; 12];
            client.read_exact(&mut status).await.unwrap();
            let _ = client.write_all(b"client-frame").await;
            let _ = client.shutdown().await;
            let rest = answer(&mut client).await;
            let got = seen.await.unwrap();
            assert!(got.contains("\r\nConnection: Upgrade\r\n"), "{got}");
            assert!(!got.contains("test-marker-token"), "{got}");
            assert_eq!(got.ends_with("client-frame"), switched, "{got}");
            assert_eq!(rest.ends_with("server-frame"), switched, "{rest}");
            proxy.shutdown();
        }
    }
}
