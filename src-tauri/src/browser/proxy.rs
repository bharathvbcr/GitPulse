//! In-process loopback-only HTTP/CONNECT egress proxy for embedded browser panes.
//!
//! Each browser pane attaches its own `LoopbackProxy` bound exclusively to
//! `127.0.0.1:0` (ephemeral port) via `WKWebsiteDataStore.proxyConfigurations`
//! (`wry::WebViewBuilder::with_proxy_config`). Every outbound HTTP request and
//! `CONNECT` tunnel from the pane is validated against [`policy::check_loopback`]
//! and resolved before dialing so only strict loopback IP addresses
//! (`127.0.0.0/8` and `::1`) can ever be reached. Non-loopback destinations
//! (including hostnames that resolve to non-loopback IPs via DNS rebinding) are
//! rejected immediately with `403 Forbidden`, logged, and reported to the pane's
//! [`EventSink`] with per-pane rate limiting.

use std::collections::{HashMap, VecDeque};
use std::future::Future;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener as StdTcpListener};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;

use super::{cap, policy, EventSink, PageEvent, PaneEvent, MAX_URL_CHARS};

/// Maximum HTTP request header size accepted from a pane before rejecting.
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// Maximum time to wait for a client to send the HTTP request head.
const HEAD_READ_TIMEOUT: Duration = Duration::from_secs(15);

/// Maximum time to wait when connecting to a verified loopback target.
const UPSTREAM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// Per-pane global rate-limit window for `SubresourceBlocked` events.
const RATE_LIMIT_WINDOW: Duration = Duration::from_secs(2);

/// Maximum `SubresourceBlocked` events emitted per pane within [`RATE_LIMIT_WINDOW`].
const RATE_LIMIT_MAX_PER_WINDOW: usize = 4;

/// Per-host cooldown so repeated requests to the same blocked host do not flood the UI.
const PER_HOST_COOLDOWN: Duration = Duration::from_secs(5);

/// Maximum distinct hosts tracked in the per-pane cooldown table.
const MAX_TRACKED_HOSTS: usize = 64;

/// HTTP 403 response body returned when the proxy blocks a non-loopback destination.
const FORBIDDEN_BODY: &[u8] = b"Blocked by Waylode loopback-only browser proxy\n";

static NEXT_PROXY_ID: AtomicU64 = AtomicU64::new(1);

fn active_proxies() -> &'static Mutex<HashMap<u64, watch::Sender<bool>>> {
    static REGISTRY: OnceLock<Mutex<HashMap<u64, watch::Sender<bool>>>> = OnceLock::new();
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Stops every running browser egress proxy listener. Safe to call from any
/// thread during Waylode shutdown (`teardown::steps`, `RunEvent::Exit`).
pub fn shutdown_all() {
    let senders: Vec<watch::Sender<bool>> = {
        let mut map = active_proxies()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        map.drain().map(|(_, tx)| tx).collect()
    };
    for tx in senders {
        let _ = tx.send(true);
    }
}

/// Returns `true` only for strict loopback IPs: `127.0.0.0/8` or `::1`.
///
/// Explicitly rejects IPv4-mapped IPv6 (`::ffff:127.0.0.1`), unspecified
/// (`0.0.0.0`, `::`), private LAN addresses, link-local, and public IPs.
pub(crate) fn is_strict_loopback_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback(),
        IpAddr::V6(v6) => v6.is_loopback(),
    }
}

/// Per-pane rate limiter for [`PageEvent::SubresourceBlocked`] notifications.
#[derive(Debug)]
struct EventRateLimiter {
    recent: VecDeque<Instant>,
    per_host: HashMap<String, Instant>,
    window: Duration,
    max_per_window: usize,
    host_cooldown: Duration,
}

impl EventRateLimiter {
    fn new() -> Self {
        Self::with_limits(
            RATE_LIMIT_WINDOW,
            RATE_LIMIT_MAX_PER_WINDOW,
            PER_HOST_COOLDOWN,
        )
    }

    fn with_limits(window: Duration, max_per_window: usize, host_cooldown: Duration) -> Self {
        Self {
            recent: VecDeque::new(),
            per_host: HashMap::new(),
            window,
            max_per_window,
            host_cooldown,
        }
    }

    /// Returns `true` if a blocked-host event for `host` should be emitted at `now`.
    fn allow(&mut self, host: &str, now: Instant) -> bool {
        while let Some(&oldest) = self.recent.front() {
            if now.saturating_duration_since(oldest) >= self.window {
                self.recent.pop_front();
            } else {
                break;
            }
        }

        if let Some(&last_seen) = self.per_host.get(host) {
            if now.saturating_duration_since(last_seen) < self.host_cooldown {
                return false;
            }
        }

        if self.recent.len() >= self.max_per_window {
            return false;
        }

        if self.per_host.len() >= MAX_TRACKED_HOSTS && !self.per_host.contains_key(host) {
            self.per_host
                .retain(|_, seen| now.saturating_duration_since(*seen) < self.host_cooldown);
            if self.per_host.len() >= MAX_TRACKED_HOSTS {
                if let Some(oldest_key) = self
                    .per_host
                    .iter()
                    .min_by_key(|(_, seen)| *seen)
                    .map(|(k, _)| k.clone())
                {
                    self.per_host.remove(&oldest_key);
                }
            }
        }

        self.recent.push_back(now);
        self.per_host.insert(host.to_owned(), now);
        true
    }
}

struct ProxyState {
    pane_id: String,
    sink: Option<EventSink>,
    limiter: Mutex<EventRateLimiter>,
}

impl ProxyState {
    fn report_blocked(&self, host: &str, reason: &str) {
        let display_host = cap(host, MAX_URL_CHARS.min(256));
        log::warn!(
            target: "browser::proxy",
            "pane {} blocked external request to {}: {}",
            self.pane_id,
            display_host,
            reason
        );
        let Some(sink) = &self.sink else {
            return;
        };
        let allowed = {
            let mut limiter = self
                .limiter
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            limiter.allow(&display_host, Instant::now())
        };
        if allowed {
            sink(PaneEvent {
                id: self.pane_id.clone(),
                event: PageEvent::SubresourceBlocked { host: display_host },
            });
        }
    }
}

/// An in-process HTTP/CONNECT egress proxy bound exclusively to `127.0.0.1:0`.
///
/// Dropping the handle (or calling [`shutdown`](Self::shutdown) or
/// [`shutdown_all`]) stops the accept loop and closes the listener cleanly.
pub struct LoopbackProxy {
    id: u64,
    port: u16,
    shutdown_tx: watch::Sender<bool>,
}

impl LoopbackProxy {
    /// Starts a loopback-only proxy on the Tauri/process tokio runtime.
    ///
    /// Binds `127.0.0.1:0` synchronously so it is safe to call from the AppKit
    /// main thread without blocking, then spawns the accept loop onto the
    /// shared tokio runtime.
    #[cfg(feature = "gui")]
    pub fn start(pane_id: String, sink: Option<EventSink>) -> io::Result<Self> {
        let (proxy, std_listener, shutdown_rx, state) = Self::prepare(pane_id, sink)?;
        tauri::async_runtime::spawn(async move {
            run_accept_loop(std_listener, shutdown_rx, state).await;
        });
        Ok(proxy)
    }

    /// Starts a loopback-only proxy on an explicit tokio runtime handle.
    pub fn start_with_handle(
        handle: &tokio::runtime::Handle,
        pane_id: String,
        sink: Option<EventSink>,
    ) -> io::Result<Self> {
        let (proxy, std_listener, shutdown_rx, state) = Self::prepare(pane_id, sink)?;
        handle.spawn(async move {
            run_accept_loop(std_listener, shutdown_rx, state).await;
        });
        Ok(proxy)
    }

    fn prepare(
        pane_id: String,
        sink: Option<EventSink>,
    ) -> io::Result<(Self, StdTcpListener, watch::Receiver<bool>, Arc<ProxyState>)> {
        let std_listener = StdTcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        std_listener.set_nonblocking(true)?;
        let port = std_listener.local_addr()?.port();
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let id = NEXT_PROXY_ID.fetch_add(1, Ordering::Relaxed);
        active_proxies()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .insert(id, shutdown_tx.clone());
        let state = Arc::new(ProxyState {
            pane_id,
            sink,
            limiter: Mutex::new(EventRateLimiter::new()),
        });
        let proxy = Self {
            id,
            port,
            shutdown_tx,
        };
        Ok((proxy, std_listener, shutdown_rx, state))
    }

    /// The ephemeral `127.0.0.1` port this proxy is listening on.
    pub fn port(&self) -> u16 {
        self.port
    }

    /// Signals the proxy listener and active tunnels to stop.
    pub fn shutdown(&self) {
        let _ = self.shutdown_tx.send(true);
        active_proxies()
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(&self.id);
    }
}

impl Drop for LoopbackProxy {
    fn drop(&mut self) {
        self.shutdown();
    }
}

async fn run_accept_loop(
    std_listener: StdTcpListener,
    mut shutdown_rx: watch::Receiver<bool>,
    state: Arc<ProxyState>,
) {
    let listener = match TcpListener::from_std(std_listener) {
        Ok(l) => l,
        Err(err) => {
            log::error!(
                target: "browser::proxy",
                "pane {} failed to register loopback proxy listener: {err}",
                state.pane_id
            );
            return;
        }
    };

    loop {
        if *shutdown_rx.borrow() {
            break;
        }
        tokio::select! {
            changed = shutdown_rx.changed() => {
                if changed.is_err() || *shutdown_rx.borrow() {
                    break;
                }
            }
            accepted = listener.accept() => {
                match accepted {
                    Ok((stream, _peer)) => {
                        let conn_state = Arc::clone(&state);
                        let conn_shutdown = shutdown_rx.clone();
                        tokio::spawn(async move {
                            handle_connection(stream, conn_state, conn_shutdown).await;
                        });
                    }
                    Err(err) => {
                        log::debug!(
                            target: "browser::proxy",
                            "pane {} proxy accept error: {err}",
                            state.pane_id
                        );
                    }
                }
            }
        }
    }
}

/// Parsed HTTP proxy request head.
struct ParsedHead {
    method: String,
    target: String,
    version: String,
    headers: Vec<(String, String)>,
    remainder: Vec<u8>,
}

async fn read_request_head(stream: &mut TcpStream) -> io::Result<Option<ParsedHead>> {
    let mut buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];

    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() >= MAX_HEADER_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "request headers exceed limit",
            ));
        }
        let n = tokio::time::timeout(HEAD_READ_TIMEOUT, stream.read(&mut chunk))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "request head timed out"))??;
        if n == 0 {
            return Ok(None);
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let head_str = String::from_utf8_lossy(&buf[..head_end - 4]);
    let mut lines = head_str.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing request line"))?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing method"))?
        .to_owned();
    let target = parts
        .next()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "missing target"))?
        .to_owned();
    let version = parts.next().unwrap_or("HTTP/1.1").to_owned();

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        if let Some((name, value)) = line.split_once(':') {
            headers.push((name.trim().to_owned(), value.trim().to_owned()));
        }
    }

    Ok(Some(ParsedHead {
        method,
        target,
        version,
        headers,
        remainder: buf[head_end..].to_vec(),
    }))
}

/// Parses a `CONNECT` authority (`host:port`, with optional `[ipv6]:port`).
fn parse_connect_authority(target: &str) -> Result<(String, u16), String> {
    let trimmed = target.trim();
    if trimmed.is_empty()
        || trimmed.contains('@')
        || trimmed.contains('/')
        || trimmed.bytes().any(|b| b.is_ascii_control() || b == b' ')
    {
        return Err(format!("invalid CONNECT authority {target:?}"));
    }
    let (host, port_str) = if let Some(rest) = trimmed.strip_prefix('[') {
        let (v6, after) = rest
            .split_once("]:")
            .ok_or_else(|| format!("invalid IPv6 CONNECT authority {target:?}"))?;
        (format!("[{v6}]"), after)
    } else {
        let (h, p) = trimmed
            .rsplit_once(':')
            .ok_or_else(|| format!("CONNECT authority {target:?} is missing a port"))?;
        if h.contains(':') {
            return Err(format!("unbracketed IPv6 CONNECT authority {target:?}"));
        }
        (h.to_owned(), p)
    };
    if host.is_empty() {
        return Err(format!("CONNECT authority {target:?} has an empty host"));
    }
    let port: u16 = port_str
        .parse()
        .map_err(|_| format!("invalid port in CONNECT authority {target:?}"))?;
    if port == 0 {
        return Err(format!(
            "port 0 is not allowed in CONNECT authority {target:?}"
        ));
    }
    Ok((host, port))
}

/// Formats a host (bracketed IPv6 or hostname/IPv4) into an unbracketed lookup
/// string suitable for `tokio::net::lookup_host`.
fn unbracket_host(host: &str) -> &str {
    host.strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host)
}

/// Validates `url_str` with [`policy::check_loopback`] and resolves the target
/// host via `resolver`, rejecting if resolution fails or if **any** resolved IP
/// address is not a strict loopback IP (`127.0.0.0/8` or `::1`).
async fn validate_and_resolve_with<F, Fut>(
    url_str: &str,
    resolver: F,
) -> Result<(String, Vec<SocketAddr>), (String, String)>
where
    F: FnOnce(String, u16) -> Fut,
    Fut: Future<Output = io::Result<Vec<SocketAddr>>>,
{
    let parsed = match policy::check_loopback(url_str) {
        Ok(url) => url,
        Err(why) => {
            let host = extract_display_host(url_str);
            return Err((host, why));
        }
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        let host = extract_display_host(url_str);
        return Err((
            host,
            format!(
                "scheme {:?} is not allowed through the proxy",
                parsed.scheme()
            ),
        ));
    }
    let Some(host_str) = parsed.host_str() else {
        return Err((
            extract_display_host(url_str),
            "destination URL has no host".to_owned(),
        ));
    };
    let port = parsed.port_or_known_default().unwrap_or(80);
    let display_host = format!("{host_str}:{port}");
    let lookup_host_str = unbracket_host(host_str).to_owned();

    let resolved = resolver(lookup_host_str, port).await.map_err(|err| {
        (
            display_host.clone(),
            format!("DNS resolution failed for {display_host}: {err}"),
        )
    })?;

    if resolved.is_empty() {
        return Err((
            display_host.clone(),
            format!("DNS resolution returned no addresses for {display_host}"),
        ));
    }

    for addr in &resolved {
        if !is_strict_loopback_ip(addr.ip()) {
            return Err((
                display_host.clone(),
                format!(
                    "resolved IP {} for {} is not a loopback address",
                    addr.ip(),
                    display_host
                ),
            ));
        }
    }

    Ok((display_host, resolved))
}

async fn validate_and_resolve_loopback(
    url_str: &str,
) -> Result<(String, Vec<SocketAddr>), (String, String)> {
    validate_and_resolve_with(url_str, |host, port| async move {
        let addrs = tokio::net::lookup_host((host.as_str(), port)).await?;
        Ok(addrs.collect())
    })
    .await
}

fn extract_display_host(raw: &str) -> String {
    if let Ok(url) = url::Url::parse(raw) {
        if let Some(host) = url.host_str() {
            return match url.port() {
                Some(port) => format!("{host}:{port}"),
                None => host.to_owned(),
            };
        }
    }
    raw.trim().to_owned()
}

async fn connect_verified_loopback(addrs: &[SocketAddr]) -> io::Result<TcpStream> {
    let mut last_err = None;
    for &addr in addrs {
        debug_assert!(is_strict_loopback_ip(addr.ip()));
        match tokio::time::timeout(UPSTREAM_CONNECT_TIMEOUT, TcpStream::connect(addr)).await {
            Ok(Ok(stream)) => return Ok(stream),
            Ok(Err(err)) => last_err = Some(err),
            Err(_) => {
                last_err = Some(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "upstream loopback connect timed out",
                ))
            }
        }
    }
    Err(last_err.unwrap_or_else(|| io::Error::new(io::ErrorKind::NotConnected, "no addresses")))
}

async fn write_error_response(stream: &mut TcpStream, status: &str, body: &[u8]) {
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(response.as_bytes()).await;
    if !body.is_empty() {
        let _ = stream.write_all(body).await;
    }
    let _ = stream.flush().await;
    let _ = stream.shutdown().await;
}

async fn handle_connection(
    mut client: TcpStream,
    state: Arc<ProxyState>,
    shutdown_rx: watch::Receiver<bool>,
) {
    let parsed = match read_request_head(&mut client).await {
        Ok(Some(head)) => head,
        Ok(None) => return,
        Err(_) => {
            write_error_response(&mut client, "400 Bad Request", b"Invalid proxy request\n").await;
            return;
        }
    };

    if parsed.method.eq_ignore_ascii_case("CONNECT") {
        handle_connect(client, parsed, state, shutdown_rx).await;
    } else {
        handle_http(client, parsed, state, shutdown_rx).await;
    }
}

async fn handle_connect(
    mut client: TcpStream,
    parsed: ParsedHead,
    state: Arc<ProxyState>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let (host, port) = match parse_connect_authority(&parsed.target) {
        Ok(hp) => hp,
        Err(why) => {
            state.report_blocked(&parsed.target, &why);
            write_error_response(&mut client, "403 Forbidden", FORBIDDEN_BODY).await;
            return;
        }
    };

    let synthetic_url = format!("http://{host}:{port}/");
    let addrs = match validate_and_resolve_loopback(&synthetic_url).await {
        Ok((_display, addrs)) => addrs,
        Err((display_host, why)) => {
            state.report_blocked(&display_host, &why);
            write_error_response(&mut client, "403 Forbidden", FORBIDDEN_BODY).await;
            return;
        }
    };

    let mut upstream = match connect_verified_loopback(&addrs).await {
        Ok(stream) => stream,
        Err(_) => {
            write_error_response(
                &mut client,
                "502 Bad Gateway",
                b"Loopback upstream unreachable\n",
            )
            .await;
            return;
        }
    };

    if client
        .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
        .await
        .is_err()
    {
        return;
    }
    if client.flush().await.is_err() {
        return;
    }
    if !parsed.remainder.is_empty() && upstream.write_all(&parsed.remainder).await.is_err() {
        return;
    }

    tokio::select! {
        _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {}
        _ = shutdown_rx.changed() => {}
    }
}

async fn handle_http(
    mut client: TcpStream,
    parsed: ParsedHead,
    state: Arc<ProxyState>,
    mut shutdown_rx: watch::Receiver<bool>,
) {
    let target_url =
        if parsed.target.starts_with("http://") || parsed.target.starts_with("https://") {
            parsed.target.clone()
        } else if parsed.target.starts_with('/') {
            let host_header = parsed
                .headers
                .iter()
                .find(|(k, _)| k.eq_ignore_ascii_case("host"))
                .map(|(_, v)| v.as_str());
            match host_header {
                Some(host) if !host.is_empty() => format!("http://{host}{}", parsed.target),
                _ => {
                    write_error_response(&mut client, "400 Bad Request", b"Missing Host header\n")
                        .await;
                    return;
                }
            }
        } else {
            state.report_blocked(&parsed.target, "unsupported proxy request target");
            write_error_response(&mut client, "403 Forbidden", FORBIDDEN_BODY).await;
            return;
        };

    let addrs = match validate_and_resolve_loopback(&target_url).await {
        Ok((_display, addrs)) => addrs,
        Err((display_host, why)) => {
            state.report_blocked(&display_host, &why);
            write_error_response(&mut client, "403 Forbidden", FORBIDDEN_BODY).await;
            return;
        }
    };

    let parsed_url = match url::Url::parse(&target_url) {
        Ok(u) => u,
        Err(_) => {
            write_error_response(&mut client, "400 Bad Request", b"Malformed target URL\n").await;
            return;
        }
    };

    let mut upstream = match connect_verified_loopback(&addrs).await {
        Ok(stream) => stream,
        Err(_) => {
            write_error_response(
                &mut client,
                "502 Bad Gateway",
                b"Loopback upstream unreachable\n",
            )
            .await;
            return;
        }
    };

    let origin_target = match parsed_url.query() {
        Some(q) => format!("{}?{q}", parsed_url.path()),
        None => parsed_url.path().to_owned(),
    };
    let origin_target = if origin_target.is_empty() {
        "/".to_owned()
    } else {
        origin_target
    };

    let is_upgrade = parsed
        .headers
        .iter()
        .any(|(k, _)| k.eq_ignore_ascii_case("upgrade"));

    let mut outbound = format!("{} {} {}\r\n", parsed.method, origin_target, parsed.version);
    let mut has_host = false;
    for (name, value) in &parsed.headers {
        if name.eq_ignore_ascii_case("proxy-connection")
            || name.eq_ignore_ascii_case("proxy-authorization")
        {
            continue;
        }
        if !is_upgrade && name.eq_ignore_ascii_case("connection") {
            continue;
        }
        if name.eq_ignore_ascii_case("host") {
            has_host = true;
        }
        outbound.push_str(name);
        outbound.push_str(": ");
        outbound.push_str(value);
        outbound.push_str("\r\n");
    }
    if !has_host {
        if let Some(host) = parsed_url.host_str() {
            outbound.push_str("Host: ");
            outbound.push_str(host);
            if let Some(port) = parsed_url.port() {
                outbound.push(':');
                outbound.push_str(&port.to_string());
            }
            outbound.push_str("\r\n");
        }
    }
    if !is_upgrade {
        outbound.push_str("Connection: close\r\n");
    }
    outbound.push_str("\r\n");

    if upstream.write_all(outbound.as_bytes()).await.is_err() {
        return;
    }
    if !parsed.remainder.is_empty() && upstream.write_all(&parsed.remainder).await.is_err() {
        return;
    }

    if is_upgrade {
        tokio::select! {
            _ = tokio::io::copy_bidirectional(&mut client, &mut upstream) => {}
            _ = shutdown_rx.changed() => {}
        }
        return;
    }

    let (mut client_read, mut client_write) = client.split();
    let (mut upstream_read, mut upstream_write) = upstream.split();

    let mut c2u = std::pin::pin!(async {
        let _ = tokio::io::copy(&mut client_read, &mut upstream_write).await;
        let _ = upstream_write.shutdown().await;
    });
    let mut u2c = std::pin::pin!(async {
        let _ = tokio::io::copy(&mut upstream_read, &mut client_write).await;
        let _ = client_write.flush().await;
        let _ = client_write.shutdown().await;
    });

    tokio::select! {
        _ = &mut u2c => {}
        _ = &mut c2u => {
            tokio::select! {
                _ = &mut u2c => {}
                _ = shutdown_rx.changed() => {}
            }
        }
        _ = shutdown_rx.changed() => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};
    use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

    fn test_runtime() -> tokio::runtime::Runtime {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("test tokio runtime")
    }

    async fn read_http_response(stream: &mut TcpStream) -> String {
        let mut buf = Vec::new();
        let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut buf)).await;
        String::from_utf8_lossy(&buf).into_owned()
    }

    #[test]
    fn strict_loopback_ip_allows_only_v4_loopback_and_v6_loopback() {
        assert!(is_strict_loopback_ip(IpAddr::V4(Ipv4Addr::new(
            127, 0, 0, 1
        ))));
        assert!(is_strict_loopback_ip(IpAddr::V4(Ipv4Addr::new(
            127, 255, 1, 2
        ))));
        assert!(is_strict_loopback_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)));

        assert!(!is_strict_loopback_ip(IpAddr::V4(Ipv4Addr::UNSPECIFIED)));
        assert!(!is_strict_loopback_ip(IpAddr::V4(Ipv4Addr::new(
            10, 0, 0, 1
        ))));
        assert!(!is_strict_loopback_ip(IpAddr::V4(Ipv4Addr::new(
            192, 168, 1, 1
        ))));
        assert!(!is_strict_loopback_ip(IpAddr::V4(Ipv4Addr::new(
            93, 184, 216, 34
        ))));
        assert!(!is_strict_loopback_ip(IpAddr::V6(Ipv6Addr::UNSPECIFIED)));
        // IPv4-mapped IPv6 ::ffff:127.0.0.1 is rejected to stay aligned with policy::check_loopback.
        assert!(!is_strict_loopback_ip(IpAddr::V6(
            "::ffff:127.0.0.1".parse().unwrap()
        )));
    }

    #[test]
    fn dns_rebinding_to_non_loopback_ip_is_rejected_before_dialing() {
        let rt = test_runtime();
        rt.block_on(async {
            // Hostname passes policy::check_loopback ("localhost"), but resolver returns a public IP.
            let err =
                validate_and_resolve_with("http://localhost:5173/", |_host, port| async move {
                    Ok(vec![SocketAddr::new(
                        IpAddr::V4(Ipv4Addr::new(93, 184, 216, 34)),
                        port,
                    )])
                })
                .await
                .expect_err("non-loopback resolution must be rejected");
            assert!(err.1.contains("not a loopback address"), "got: {err:?}");

            // Mixed resolution (loopback + non-loopback) is also rejected.
            let err =
                validate_and_resolve_with("http://localhost:5173/", |_host, port| async move {
                    Ok(vec![
                        SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port),
                        SocketAddr::new(IpAddr::V4(Ipv4Addr::new(10, 0, 0, 5)), port),
                    ])
                })
                .await
                .expect_err("mixed resolution must be rejected");
            assert!(err.1.contains("not a loopback address"), "got: {err:?}");

            // Non-loopback hostname is rejected before resolver is even called.
            let resolver_called = Arc::new(AtomicBool::new(false));
            let called_flag = Arc::clone(&resolver_called);
            let err =
                validate_and_resolve_with("https://example.com/", move |_host, port| async move {
                    called_flag.store(true, AtomicOrdering::SeqCst);
                    Ok(vec![SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port)])
                })
                .await
                .expect_err("external domain must be rejected before DNS");
            assert!(!resolver_called.load(AtomicOrdering::SeqCst));
            assert!(err.0.contains("example.com"), "got: {err:?}");
        });
    }

    #[test]
    fn rate_limiter_caps_burst_and_deduplicates_same_host() {
        let mut limiter =
            EventRateLimiter::with_limits(Duration::from_secs(2), 3, Duration::from_secs(5));
        let t0 = Instant::now();

        // Same host repeated rapidly is only emitted once within cooldown.
        assert!(limiter.allow("a.example.com:443", t0));
        assert!(!limiter.allow("a.example.com:443", t0 + Duration::from_millis(50)));

        // Distinct hosts fill the global window up to max_per_window (3).
        assert!(limiter.allow("b.example.com:443", t0 + Duration::from_millis(100)));
        assert!(limiter.allow("c.example.com:443", t0 + Duration::from_millis(200)));
        // 4th distinct host within 2s is rate-limited.
        assert!(!limiter.allow("d.example.com:443", t0 + Duration::from_millis(300)));

        // After the 2s global window elapses, a new host is allowed again,
        // while the original host is still within its 5s per-host cooldown.
        assert!(limiter.allow("d.example.com:443", t0 + Duration::from_secs(3)));
        assert!(!limiter.allow("a.example.com:443", t0 + Duration::from_secs(4)));
        // Original host is allowed again once its 5s cooldown elapses.
        assert!(limiter.allow("a.example.com:443", t0 + Duration::from_secs(6)));
    }

    #[test]
    fn proxy_forwards_loopback_http_and_blocks_external_hosts() {
        let rt = test_runtime();
        rt.block_on(async {
            // Start a local loopback HTTP server.
            let upstream = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
            let upstream_port = upstream.local_addr().unwrap().port();
            tokio::spawn(async move {
                while let Ok((mut s, _)) = upstream.accept().await {
                    tokio::spawn(async move {
                        let mut buf = [0u8; 2048];
                        let n = s.read(&mut buf).await.unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let body = if req.starts_with("POST /echo ") {
                            "echo-ok"
                        } else {
                            "loopback-ok"
                        };
                        let resp = format!(
                            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                            body.len()
                        );
                        let _ = s.write_all(resp.as_bytes()).await;
                    });
                }
            });

            let events: Arc<Mutex<Vec<PaneEvent>>> = Arc::default();
            let sink_events = Arc::clone(&events);
            let sink: EventSink = Arc::new(move |ev| {
                sink_events.lock().unwrap().push(ev);
            });

            let proxy = LoopbackProxy::start_with_handle(
                rt.handle(),
                "pane-test".to_owned(),
                Some(sink),
            )
            .expect("start loopback proxy");
            let proxy_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), proxy.port());

            // 1. Loopback HTTP GET succeeds.
            let mut client = TcpStream::connect(proxy_addr).await.unwrap();
            let req = format!(
                "GET http://127.0.0.1:{upstream_port}/hello HTTP/1.1\r\nHost: 127.0.0.1:{upstream_port}\r\nProxy-Connection: keep-alive\r\n\r\n"
            );
            client.write_all(req.as_bytes()).await.unwrap();
            let resp = read_http_response(&mut client).await;
            assert!(resp.starts_with("HTTP/1.1 200 OK"), "got: {resp}");
            assert!(resp.ends_with("loopback-ok"), "got: {resp}");

            // 2. Loopback HTTP POST with body succeeds.
            let mut client = TcpStream::connect(proxy_addr).await.unwrap();
            let req = format!(
                "POST http://localhost:{upstream_port}/echo HTTP/1.1\r\nHost: localhost:{upstream_port}\r\nContent-Length: 4\r\n\r\nping"
            );
            client.write_all(req.as_bytes()).await.unwrap();
            let resp = read_http_response(&mut client).await;
            assert!(resp.starts_with("HTTP/1.1 200 OK"), "got: {resp}");
            assert!(resp.ends_with("echo-ok"), "got: {resp}");

            // 3. Loopback CONNECT tunnel succeeds.
            let mut client = TcpStream::connect(proxy_addr).await.unwrap();
            let req = format!(
                "CONNECT 127.0.0.1:{upstream_port} HTTP/1.1\r\nHost: 127.0.0.1:{upstream_port}\r\n\r\n"
            );
            client.write_all(req.as_bytes()).await.unwrap();
            let mut established = [0u8; 64];
            let n = client.read(&mut established).await.unwrap();
            let line = String::from_utf8_lossy(&established[..n]);
            assert!(
                line.starts_with("HTTP/1.1 200 Connection Established"),
                "got: {line}"
            );
            client
                .write_all(b"GET /tunneled HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
            let tunneled = read_http_response(&mut client).await;
            assert!(tunneled.starts_with("HTTP/1.1 200 OK"), "got: {tunneled}");
            assert!(tunneled.ends_with("loopback-ok"), "got: {tunneled}");

            // 4. External HTTP request is rejected with 403 Forbidden.
            let mut client = TcpStream::connect(proxy_addr).await.unwrap();
            client
                .write_all(b"GET http://example.com/beacon HTTP/1.1\r\nHost: example.com\r\n\r\n")
                .await
                .unwrap();
            let resp = read_http_response(&mut client).await;
            assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "got: {resp}");

            // 5. External CONNECT tunnel is rejected with 403 Forbidden.
            let mut client = TcpStream::connect(proxy_addr).await.unwrap();
            client
                .write_all(b"CONNECT 192.0.2.1:443 HTTP/1.1\r\nHost: 192.0.2.1:443\r\n\r\n")
                .await
                .unwrap();
            let resp = read_http_response(&mut client).await;
            assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "got: {resp}");

            // 6. IPv4-mapped IPv6 CONNECT is rejected with 403 Forbidden.
            let mut client = TcpStream::connect(proxy_addr).await.unwrap();
            client
                .write_all(b"CONNECT [::ffff:7f00:1]:80 HTTP/1.1\r\nHost: [::ffff:7f00:1]:80\r\n\r\n")
                .await
                .unwrap();
            let resp = read_http_response(&mut client).await;
            assert!(resp.starts_with("HTTP/1.1 403 Forbidden"), "got: {resp}");

            // Verify blocked events were emitted to the pane sink.
            let recorded = events.lock().unwrap().clone();
            assert!(
                recorded.iter().any(|e| matches!(
                    &e.event,
                    PageEvent::SubresourceBlocked { host } if e.id == "pane-test" && host.contains("example.com")
                )),
                "expected example.com SubresourceBlocked event, got: {recorded:?}"
            );
            assert!(
                recorded.iter().any(|e| matches!(
                    &e.event,
                    PageEvent::SubresourceBlocked { host } if e.id == "pane-test" && host.contains("192.0.2.1")
                )),
                "expected 192.0.2.1 SubresourceBlocked event, got: {recorded:?}"
            );

            // 7. Shutdown stops the listener cleanly.
            proxy.shutdown();
            let closed = tokio::time::timeout(Duration::from_secs(2), async {
                while TcpStream::connect(proxy_addr).await.is_ok() {
                    tokio::task::yield_now().await;
                }
            })
            .await;
            assert!(
                closed.is_ok(),
                "proxy listener should be closed after shutdown"
            );
        });
    }

    #[test]
    fn proxy_forwards_ipv6_loopback_when_available() {
        let rt = test_runtime();
        rt.block_on(async {
            let Ok(upstream) = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await else {
                // Skip if the container/kernel has IPv6 disabled.
                return;
            };
            let upstream_port = upstream.local_addr().unwrap().port();
            tokio::spawn(async move {
                if let Ok((mut s, _)) = upstream.accept().await {
                    let mut buf = [0u8; 1024];
                    let _ = s.read(&mut buf).await;
                    let _ = s
                        .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\nConnection: close\r\n\r\nipv6")
                        .await;
                }
            });

            let proxy = LoopbackProxy::start_with_handle(rt.handle(), "pane-v6".to_owned(), None)
                .expect("start loopback proxy");
            let proxy_addr = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), proxy.port());

            let mut client = TcpStream::connect(proxy_addr).await.unwrap();
            let req = format!(
                "GET http://[::1]:{upstream_port}/v6 HTTP/1.1\r\nHost: [::1]:{upstream_port}\r\n\r\n"
            );
            client.write_all(req.as_bytes()).await.unwrap();
            let resp = read_http_response(&mut client).await;
            assert!(resp.starts_with("HTTP/1.1 200 OK"), "got: {resp}");
            assert!(resp.ends_with("ipv6"), "got: {resp}");
        });
    }
}
