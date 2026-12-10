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
//! - Forward-proxy credential injection is strictly bound to exact `http://`
//!   origins (`matching_credential_headers`), and HTTPS `CONNECT` tunnels pass
//!   end-to-end encrypted without MITM header injection.
//! - For bound HTTPS provider API endpoints (`api.anthropic.com`, `api.openai.com`,
//!   `api.x.ai`, `generativelanguage.googleapis.com`, etc.), the proxy also exposes
//!   authenticated local reverse-proxy routes (`/_waylode_proxy/<auth_token>/<slug>/...`).
//!   Children receive provider base-URL overrides (`ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`,
//!   `XAI_BASE_URL`, `GOOGLE_GEMINI_BASE_URL`) plus `waylode-proxy-placeholder:<VAR>`,
//!   and the host proxy strips the placeholder, injects the real credential header, and
//!   originates TLS to the validated upstream origin using `rustls`.
//! - Every decision is recorded in a bounded ring buffer (`EgressAuditLog`) with
//!   secrets redacted.

use crate::isolation::policy::{EgressMode, EgressPolicy};
use base64::Engine as _;
use std::collections::{HashMap, VecDeque};
use std::io::{Read as _, Write as _};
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
/// Only injects on `http://` origins (plain HTTP forward-proxy / local endpoint), never on
/// plaintext port-443 upgrades.
pub fn matching_credential_headers<'a>(
    policy: &'a EgressPolicy,
    secrets: &'a ProxySecretStore,
    origin: &str,
) -> Vec<(String, String)> {
    matching_credential_headers_inner(policy, secrets, origin, false)
}

/// Finds matching [`CredentialBinding`] entries for a local reverse-proxy route whose
/// upstream origin may be `https://` (TLS originated by the host proxy) or `http://`.
pub fn matching_credential_headers_for_reverse_proxy<'a>(
    policy: &'a EgressPolicy,
    secrets: &'a ProxySecretStore,
    upstream_origin: &str,
) -> Vec<(String, String)> {
    matching_credential_headers_inner(policy, secrets, upstream_origin, true)
}

fn matching_credential_headers_inner<'a>(
    policy: &'a EgressPolicy,
    secrets: &'a ProxySecretStore,
    origin: &str,
    allow_https: bool,
) -> Vec<(String, String)> {
    let Some(norm_origin) = canonical_origin(origin) else {
        return Vec::new();
    };
    let scheme_ok =
        norm_origin.starts_with("http://") || (allow_https && norm_origin.starts_with("https://"));
    if !scheme_ok {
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

/// Path prefix used for local reverse-proxy origin mapping on the loopback egress proxy.
pub const REVERSE_PROXY_PREFIX: &str = "/_waylode_proxy/";

/// Maps a local reverse-proxy path slug to an upstream provider origin and optional
/// provider base-URL environment variable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReverseProxyRoute {
    pub slug: String,
    pub upstream_origin: String,
    pub base_url_env_var: Option<String>,
}

fn known_provider_route_meta(canonical: &str) -> Option<(&'static str, &'static str)> {
    match canonical {
        "https://api.anthropic.com" => Some(("anthropic", "ANTHROPIC_BASE_URL")),
        "https://api.openai.com" => Some(("openai", "OPENAI_BASE_URL")),
        "https://api.x.ai" => Some(("xai", "XAI_BASE_URL")),
        "https://generativelanguage.googleapis.com" => Some(("gemini", "GOOGLE_GEMINI_BASE_URL")),
        _ => None,
    }
}

/// Derives deterministic local reverse-proxy routes from `policy.credential_bindings`.
pub fn reverse_proxy_routes_for_policy(policy: &EgressPolicy) -> Vec<ReverseProxyRoute> {
    let mut routes: Vec<ReverseProxyRoute> = Vec::new();
    let mut seen_origins: Vec<String> = Vec::new();
    let mut custom_idx = 0usize;

    for binding in &policy.credential_bindings {
        for raw_origin in &binding.allowed_origins {
            let Some(canon) = canonical_origin(raw_origin) else {
                continue;
            };
            if seen_origins.contains(&canon) {
                continue;
            }
            seen_origins.push(canon.clone());
            if let Some((slug, env_var)) = known_provider_route_meta(&canon) {
                routes.push(ReverseProxyRoute {
                    slug: slug.to_owned(),
                    upstream_origin: canon,
                    base_url_env_var: Some(env_var.to_owned()),
                });
            } else {
                let slug = format!("origin-{custom_idx}");
                custom_idx += 1;
                routes.push(ReverseProxyRoute {
                    slug,
                    upstream_origin: canon,
                    base_url_env_var: None,
                });
            }
        }
    }
    routes
}

/// Builds the local reverse-proxy base URL for a route slug.
pub fn reverse_proxy_base_url(
    proxy_host_port: &str,
    auth_token: Option<&str>,
    slug: &str,
) -> String {
    let authority = proxy_host_port
        .trim()
        .trim_start_matches("http://")
        .trim_start_matches("https://")
        .trim_end_matches('/');
    let authority = authority
        .rsplit_once('@')
        .map(|(_, host_port)| host_port)
        .unwrap_or(authority);
    match auth_token.filter(|t| !t.is_empty()) {
        Some(tok) => format!("http://{authority}{REVERSE_PROXY_PREFIX}{tok}/{slug}"),
        None => format!("http://{authority}{REVERSE_PROXY_PREFIX}{slug}"),
    }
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

/// Extends [`sanitized_child_env`] by also setting provider base-URL environment variables
/// (`ANTHROPIC_BASE_URL`, `OPENAI_BASE_URL`, `XAI_BASE_URL`, `GOOGLE_GEMINI_BASE_URL`)
/// pointing at the authenticated local reverse-proxy routes for any bound HTTPS provider
/// origins present in `policy.credential_bindings`.
pub fn sanitized_child_env_with_reverse_proxy(
    base_env: &[(String, String)],
    policy: &EgressPolicy,
    proxy_url: &str,
    auth_token: Option<&str>,
) -> HashMap<String, String> {
    let mut out = sanitized_child_env(base_env, policy, proxy_url);
    for route in reverse_proxy_routes_for_policy(policy) {
        if let Some(env_var) = route.base_url_env_var {
            out.insert(
                env_var,
                reverse_proxy_base_url(proxy_url, auth_token, &route.slug),
            );
        }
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

    let mut client = reader.into_inner();

    if !method.eq_ignore_ascii_case("CONNECT") && target.starts_with(REVERSE_PROXY_PREFIX) {
        return handle_reverse_proxy_request(
            client,
            &method,
            &target,
            &version,
            &head_lines,
            &policy,
            &secrets,
            &audit,
            auth_token.as_deref().map(String::as_str),
            allow_loopback_for_test,
        )
        .await;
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
            &mut client,
            407,
            "Proxy Authentication Required",
            "Proxy authentication required",
        )
        .await;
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

    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn handle_reverse_proxy_request(
    mut client: TcpStream,
    method: &str,
    target: &str,
    version: &str,
    head_lines: &[String],
    policy: &EgressPolicy,
    secrets: &ProxySecretStore,
    audit: &EgressAuditLog,
    expected_token: Option<&str>,
    allow_loopback_for_test: bool,
) -> Result<(), String> {
    let rest = target
        .strip_prefix(REVERSE_PROXY_PREFIX)
        .unwrap_or_default();
    let after_token = match expected_token {
        Some(expected) => {
            let Some((provided_tok, remainder)) = rest.split_once('/') else {
                audit.record(EgressAuditEntry {
                    timestamp_secs: now_secs(),
                    method: method.to_owned(),
                    target_host: String::new(),
                    target_origin: String::new(),
                    decision: EgressDecision::BlockedUnauthorized,
                    credential_injected: false,
                    detail: "missing reverse-proxy session token".into(),
                });
                let _ = write_error_response(
                    &mut client,
                    407,
                    "Proxy Authentication Required",
                    "Reverse-proxy authentication required",
                )
                .await;
                return Ok(());
            };
            if !ct_eq(provided_tok.as_bytes(), expected.as_bytes()) {
                audit.record(EgressAuditEntry {
                    timestamp_secs: now_secs(),
                    method: method.to_owned(),
                    target_host: String::new(),
                    target_origin: String::new(),
                    decision: EgressDecision::BlockedUnauthorized,
                    credential_injected: false,
                    detail: "invalid reverse-proxy session token".into(),
                });
                let _ = write_error_response(
                    &mut client,
                    407,
                    "Proxy Authentication Required",
                    "Reverse-proxy authentication required",
                )
                .await;
                return Ok(());
            }
            remainder
        }
        None => rest,
    };

    let (slug, upstream_path_and_query) = match after_token.split_once('/') {
        Some((s, tail)) => (s, format!("/{tail}")),
        None => match after_token.split_once('?') {
            Some((s, q)) => (s, format!("/?{q}")),
            None => (after_token, "/".to_owned()),
        },
    };

    let routes = reverse_proxy_routes_for_policy(policy);
    let Some(route) = routes.into_iter().find(|r| r.slug == slug) else {
        audit.record(EgressAuditEntry {
            timestamp_secs: now_secs(),
            method: method.to_owned(),
            target_host: String::new(),
            target_origin: String::new(),
            decision: EgressDecision::BlockedInvalidTarget,
            credential_injected: false,
            detail: format!("unknown reverse-proxy route '{slug}'"),
        });
        let _ = write_error_response(&mut client, 404, "Not Found", "Unknown reverse-proxy route")
            .await;
        return Ok(());
    };

    let Ok(upstream_url) = Url::parse(&route.upstream_origin) else {
        let _ =
            write_error_response(&mut client, 400, "Bad Request", "Invalid upstream origin").await;
        return Ok(());
    };
    let host = upstream_url
        .host_str()
        .unwrap_or_default()
        .trim_end_matches('.')
        .to_owned();
    let is_https = upstream_url.scheme().eq_ignore_ascii_case("https");
    let port = upstream_url
        .port_or_known_default()
        .unwrap_or(if is_https { 443 } else { 80 });
    let origin = route.upstream_origin.clone();

    let host_decision = evaluate_egress_host(policy, &host, allow_loopback_for_test);
    if host_decision != EgressDecision::Allowed {
        audit.record(EgressAuditEntry {
            timestamp_secs: now_secs(),
            method: method.to_owned(),
            target_host: host.clone(),
            target_origin: origin,
            decision: host_decision,
            credential_injected: false,
            detail: format!("blocked reverse-proxy request to {host}"),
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

    let injected_headers = matching_credential_headers_for_reverse_proxy(policy, secrets, &origin);
    audit.record(EgressAuditEntry {
        timestamp_secs: now_secs(),
        method: method.to_owned(),
        target_host: host.clone(),
        target_origin: origin.clone(),
        decision: EgressDecision::Allowed,
        credential_injected: !injected_headers.is_empty(),
        detail: "reverse-proxy request forwarded".into(),
    });

    let host_header = if (is_https && port == 443) || (!is_https && port == 80) {
        host.clone()
    } else {
        format!("{host}:{port}")
    };

    let mut outbound_req = format!("{method} {upstream_path_and_query} {version}\r\n");
    outbound_req.push_str(&format!("Host: {host_header}\r\n"));

    let injected_names: Vec<String> = injected_headers
        .iter()
        .map(|(k, _)| k.to_ascii_lowercase())
        .collect();
    let mut saw_connection = false;
    for header in head_lines.iter().skip(1) {
        let lower = header.to_ascii_lowercase();
        if lower.starts_with("proxy-connection:")
            || lower.starts_with("proxy-authorization:")
            || lower.starts_with("host:")
        {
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

    let mut upstream = TcpStream::connect(validated_addrs.as_slice())
        .await
        .map_err(|e| format!("reverse-proxy upstream connect failed: {e}"))?;

    if is_https {
        proxy_https_upstream(&mut client, upstream, &host, outbound_req.as_bytes()).await
    } else {
        upstream
            .write_all(outbound_req.as_bytes())
            .await
            .map_err(|e| format!("reverse-proxy upstream write error: {e}"))?;
        let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
        Ok(())
    }
}

async fn flush_tls_writes(
    conn: &mut rustls::ClientConnection,
    upstream: &mut TcpStream,
) -> Result<(), String> {
    let mut buf = Vec::new();
    while conn.wants_write() {
        buf.clear();
        conn.write_tls(&mut buf)
            .map_err(|e| format!("TLS write_tls failed: {e}"))?;
        if !buf.is_empty() {
            upstream
                .write_all(&buf)
                .await
                .map_err(|e| format!("TLS upstream socket write failed: {e}"))?;
        }
    }
    Ok(())
}

async fn proxy_https_upstream(
    client: &mut TcpStream,
    mut upstream: TcpStream,
    host: &str,
    outbound_head: &[u8],
) -> Result<(), String> {
    let tls_config = crate::remote::tunnel::relay_tls_client_config()?;
    let server_name = rustls::pki_types::ServerName::try_from(host.to_owned())
        .map_err(|e| format!("invalid TLS server name '{host}': {e}"))?;
    let mut conn = rustls::ClientConnection::new(tls_config, server_name)
        .map_err(|e| format!("failed to initialize TLS client connection: {e}"))?;

    let mut tls_in = vec![0u8; 16 * 1024];
    let mut plain_out = vec![0u8; 16 * 1024];

    flush_tls_writes(&mut conn, &mut upstream).await?;
    while conn.is_handshaking() {
        let n = upstream
            .read(&mut tls_in)
            .await
            .map_err(|e| format!("TLS handshake read failed: {e}"))?;
        if n == 0 {
            return Err("TLS upstream closed during handshake".into());
        }
        let mut slice = &tls_in[..n];
        while !slice.is_empty() {
            conn.read_tls(&mut slice)
                .map_err(|e| format!("TLS handshake read_tls failed: {e}"))?;
            conn.process_new_packets()
                .map_err(|e| format!("TLS handshake packet error: {e}"))?;
        }
        flush_tls_writes(&mut conn, &mut upstream).await?;
    }

    conn.writer()
        .write_all(outbound_head)
        .map_err(|e| format!("TLS request write failed: {e}"))?;
    flush_tls_writes(&mut conn, &mut upstream).await?;

    let mut client_in = vec![0u8; 16 * 1024];
    let mut client_eof = false;

    loop {
        tokio::select! {
            res = client.read(&mut client_in), if !client_eof => {
                match res {
                    Ok(0) => {
                        client_eof = true;
                        conn.send_close_notify();
                        let _ = flush_tls_writes(&mut conn, &mut upstream).await;
                    }
                    Ok(n) => {
                        conn.writer()
                            .write_all(&client_in[..n])
                            .map_err(|e| format!("TLS body write failed: {e}"))?;
                        flush_tls_writes(&mut conn, &mut upstream).await?;
                    }
                    Err(_) => {
                        client_eof = true;
                        conn.send_close_notify();
                        let _ = flush_tls_writes(&mut conn, &mut upstream).await;
                    }
                }
            }
            res = upstream.read(&mut tls_in) => {
                let n = match res {
                    Ok(0) => break,
                    Ok(n) => n,
                    Err(_) => break,
                };
                let mut slice = &tls_in[..n];
                let mut peer_closed = false;
                while !slice.is_empty() {
                    conn.read_tls(&mut slice)
                        .map_err(|e| format!("TLS read_tls failed: {e}"))?;
                    let io_state = conn
                        .process_new_packets()
                        .map_err(|e| format!("TLS process_new_packets failed: {e}"))?;
                    if io_state.peer_has_closed() {
                        peer_closed = true;
                    }
                    loop {
                        match conn.reader().read(&mut plain_out) {
                            Ok(0) => break,
                            Ok(m) => {
                                if client.write_all(&plain_out[..m]).await.is_err() {
                                    return Ok(());
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => break,
                            Err(_) => return Ok(()),
                        }
                    }
                }
                let _ = flush_tls_writes(&mut conn, &mut upstream).await;
                if peer_closed {
                    break;
                }
            }
        }
    }
    let _ = client.flush().await;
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
    fn reverse_proxy_routes_and_env_map_known_https_provider_endpoints() {
        let policy = EgressPolicy {
            mode: EgressMode::Allowlist,
            allowed_domains: vec!["api.anthropic.com".into(), "api.openai.com".into()],
            credential_bindings: vec![
                CredentialBinding {
                    env_var: "ANTHROPIC_API_KEY".into(),
                    allowed_origins: vec!["https://api.anthropic.com".into()],
                    header_name: "x-api-key".into(),
                    header_prefix: None,
                },
                CredentialBinding {
                    env_var: "OPENAI_API_KEY".into(),
                    allowed_origins: vec!["https://api.openai.com".into()],
                    header_name: "authorization".into(),
                    header_prefix: Some("Bearer ".into()),
                },
            ],
            ..Default::default()
        };

        let mut secrets = ProxySecretStore::default();
        secrets
            .secrets_by_env
            .insert("ANTHROPIC_API_KEY".into(), "sk-ant-secret".into());

        // Forward-proxy HTTP-only matcher still refuses https:// origins.
        assert!(
            matching_credential_headers(&policy, &secrets, "https://api.anthropic.com").is_empty()
        );
        // Reverse-proxy matcher accepts bound https:// origins (host proxy originates TLS).
        assert_eq!(
            matching_credential_headers_for_reverse_proxy(
                &policy,
                &secrets,
                "https://api.anthropic.com"
            ),
            vec![("x-api-key".to_owned(), "sk-ant-secret".to_owned())]
        );

        let env = sanitized_child_env_with_reverse_proxy(
            &[],
            &policy,
            "http://waylode:tok123@127.0.0.1:4555",
            Some("tok123"),
        );
        assert_eq!(
            env.get("ANTHROPIC_API_KEY").map(String::as_str),
            Some("waylode-proxy-placeholder:ANTHROPIC_API_KEY")
        );
        assert_eq!(
            env.get("OPENAI_API_KEY").map(String::as_str),
            Some("waylode-proxy-placeholder:OPENAI_API_KEY")
        );
        assert_eq!(
            env.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:4555/_waylode_proxy/tok123/anthropic")
        );
        assert_eq!(
            env.get("OPENAI_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:4555/_waylode_proxy/tok123/openai")
        );
    }

    #[tokio::test]
    async fn reverse_proxy_route_authenticates_rewrites_host_and_injects_real_credential() {
        let upstream_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let upstream_port = upstream_listener.local_addr().unwrap().port();

        let upstream_task = tokio::spawn(async move {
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
            inject_credential_origins: vec![format!("http://127.0.0.1:{upstream_port}")],
            credential_bindings: vec![CredentialBinding {
                env_var: "OPENAI_API_KEY".into(),
                allowed_origins: vec![format!("http://127.0.0.1:{upstream_port}")],
                header_name: "authorization".into(),
                header_prefix: Some("Bearer ".into()),
            }],
        };
        let mut secrets = ProxySecretStore::default();
        secrets
            .secrets_by_env
            .insert("OPENAI_API_KEY".into(), "sk-real-openai-key".into());

        let proxy = start_egress_proxy_for_test(policy, secrets, Some("rp-tok".into()))
            .await
            .unwrap();

        // 1. Bad token is rejected with 407.
        let mut bad = TcpStream::connect(proxy.addr).await.unwrap();
        bad.write_all(
            b"POST /_waylode_proxy/wrong-tok/origin-0/v1/responses HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
        )
        .await
        .unwrap();
        let mut bad_resp = String::new();
        bad.read_to_string(&mut bad_resp).await.unwrap();
        assert!(bad_resp.starts_with("HTTP/1.1 407"), "bad_resp={bad_resp}");

        // 2. Valid token strips placeholder and injects real Authorization header.
        let mut ok_client = TcpStream::connect(proxy.addr).await.unwrap();
        ok_client
            .write_all(
                b"POST /_waylode_proxy/rp-tok/origin-0/v1/responses?stream=true HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer waylode-proxy-placeholder:OPENAI_API_KEY\r\nConnection: close\r\n\r\n",
            )
            .await
            .unwrap();
        let mut ok_resp = String::new();
        ok_client.read_to_string(&mut ok_resp).await.unwrap();
        assert!(
            ok_resp.contains("POST /v1/responses?stream=true HTTP/1.1"),
            "ok_resp={ok_resp}"
        );
        assert!(
            ok_resp.contains(&format!("Host: 127.0.0.1:{upstream_port}")),
            "ok_resp={ok_resp}"
        );
        assert!(
            ok_resp.contains("authorization: Bearer sk-real-openai-key"),
            "ok_resp={ok_resp}"
        );
        assert!(!ok_resp.contains("waylode-proxy-placeholder"));
        assert!(!ok_resp.contains("rp-tok"));

        let _ = upstream_task.await;
        proxy.shutdown();
    }
}
