//! Loopback HTTP/WebSocket reverse-proxy gateway for embedded browser panes.
//!
//! Raw `wry` child webviews do not inherit Tauri's `tauri.conf.json` CSP, so
//! local pages opened inside a browser pane could otherwise load remote
//! subresources (`fetch`, `XMLHttpRequest`, `WebSocket`, `<script>`, `<link>`,
//! `<img>`, etc.). This gateway binds exclusively to `127.0.0.1:0`, validates
//! every upstream target and redirect against [`super::policy::check_loopback`],
//! strips upstream CSP headers, and injects a strict loopback-only
//! `Content-Security-Policy` header on every proxied response.
//!
//! Each browser session is issued a 128-bit random token embedded in its
//! gateway path prefix (`/__waylode_gw/<token>/<base64url(origin)>/...`) and
//! mirrored into an `HttpOnly; SameSite=Lax; Path=/` cookie inside the pane's
//! isolated non-persistent data store. Requests without a valid active session
//! token are rejected with `403 Forbidden`, preventing unrelated local
//! processes from abusing the gateway.

use super::{cap, policy, EventSink, PageEvent, PaneEvent, MAX_URL_CHARS};
use base64::Engine as _;
use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr, TcpListener as StdTcpListener};
use std::sync::{Arc, OnceLock, RwLock};
use std::time::Duration;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::Notify;
use url::Url;

/// URL path prefix for gateway-routed requests.
pub const GATEWAY_PREFIX: &str = "/__waylode_gw/";

/// Cookie name used to authenticate root-relative subresources and WebSocket
/// upgrades originating from a proxied pane.
const SESSION_COOKIE_NAME: &str = "__waylode_gw";

/// Maximum HTTP request header block size accepted by the gateway.
const MAX_REQUEST_HEAD_BYTES: usize = 64 * 1024;

/// Maximum HTTP request body size buffered when forwarding to upstream.
const MAX_REQUEST_BODY_BYTES: usize = 32 * 1024 * 1024;

/// Maximum CSP violation report body size accepted on `csp-report`.
const MAX_CSP_REPORT_BYTES: usize = 16 * 1024;

/// Socket read/connect timeout for gateway connections.
const IO_TIMEOUT: Duration = Duration::from_secs(30);

/// Hop-by-hop HTTP headers that must not be forwarded verbatim.
const HOP_BY_HOP_HEADERS: &[&str] = &[
    "connection",
    "keep-alive",
    "proxy-authenticate",
    "proxy-authorization",
    "te",
    "trailers",
    "transfer-encoding",
    "upgrade",
];

#[derive(Clone)]
struct SessionEntry {
    session_id: String,
    token: String,
    upstream_origin: String,
    sink: Option<EventSink>,
}

#[derive(Default)]
struct SessionTable {
    by_id: HashMap<String, SessionEntry>,
    by_token: HashMap<String, String>,
}

/// A running local loopback reverse-proxy gateway bound to `127.0.0.1:<port>`.
pub struct Gateway {
    addr: SocketAddr,
    sessions: Arc<RwLock<SessionTable>>,
    shutdown: Arc<Notify>,
}

static GLOBAL_GATEWAY: OnceLock<Result<Gateway, String>> = OnceLock::new();

/// Returns the process-wide loopback CSP reverse-proxy gateway, starting it on
/// first use.
pub fn global() -> Result<&'static Gateway, String> {
    GLOBAL_GATEWAY
        .get_or_init(Gateway::start)
        .as_ref()
        .map_err(Clone::clone)
}

/// Translates a gateway URL back to the user-visible loopback URL if the global
/// gateway is running and recognizes it; otherwise returns `raw_url` unchanged.
pub fn display_url(session_id: Option<&str>, raw_url: &str) -> String {
    match GLOBAL_GATEWAY.get() {
        Some(Ok(gw)) => gw.to_display_url(session_id, raw_url),
        _ => raw_url.to_owned(),
    }
}

/// Unregisters a session from the global gateway (if running), invalidating its
/// per-session token.
pub fn unregister_global(session_id: &str) {
    if let Some(Ok(gw)) = GLOBAL_GATEWAY.get() {
        gw.unregister(session_id);
    }
}

/// Unregisters all sessions from the global gateway (if running).
pub fn unregister_all_global() {
    if let Some(Ok(gw)) = GLOBAL_GATEWAY.get() {
        gw.unregister_all();
    }
}

/// Returns `true` if `session_id` is currently registered with the global gateway.
pub fn has_session_global(session_id: &str) -> bool {
    matches!(GLOBAL_GATEWAY.get(), Some(Ok(gw)) if gw.has_session(session_id))
}

/// Returns `true` if `raw_url` points at the global gateway's origin.
pub fn is_gateway_url_global(raw_url: &str) -> bool {
    matches!(GLOBAL_GATEWAY.get(), Some(Ok(gw)) if gw.is_gateway_url(raw_url))
}

impl Drop for Gateway {
    fn drop(&mut self) {
        self.shutdown.notify_waiters();
    }
}

impl Gateway {
    /// Starts a new loopback reverse-proxy gateway bound exclusively to
    /// `127.0.0.1:0` on a dedicated background Tokio runtime thread.
    pub fn start() -> Result<Self, String> {
        let std_listener = StdTcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))
            .map_err(|e| format!("could not bind browser CSP gateway on 127.0.0.1:0: {e}"))?;
        std_listener
            .set_nonblocking(true)
            .map_err(|e| format!("could not configure browser CSP gateway socket: {e}"))?;
        let addr = std_listener
            .local_addr()
            .map_err(|e| format!("could not read browser CSP gateway address: {e}"))?;

        let sessions = Arc::new(RwLock::new(SessionTable::default()));
        let shutdown = Arc::new(Notify::new());
        let http_client = build_upstream_client()?;

        let loop_sessions = sessions.clone();
        let loop_shutdown = shutdown.clone();
        crate::supervisor::spawn_once(
            format!("browser-csp-gw-{}", addr.port()),
            "browser-csp-gateway",
            move || {
                let rt = match tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(2)
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(e) => {
                        log::error!(
                            target: "browser",
                            "browser CSP gateway runtime failed to start: {e}"
                        );
                        return;
                    }
                };
                rt.block_on(async move {
                    let listener = match TcpListener::from_std(std_listener) {
                        Ok(l) => l,
                        Err(e) => {
                            log::error!(
                                target: "browser",
                                "browser CSP gateway listener failed: {e}"
                            );
                            return;
                        }
                    };
                    let mut tasks = tokio::task::JoinSet::new();
                    loop {
                        tokio::select! {
                            _ = loop_shutdown.notified() => break,
                            Some(res) = tasks.join_next(), if !tasks.is_empty() => {
                                if let Err(err) = res {
                                    if err.is_panic() {
                                        log::error!(
                                            target: "browser",
                                            "browser CSP gateway connection task panicked: {err}"
                                        );
                                    }
                                }
                            }
                            accepted = listener.accept() => {
                                match accepted {
                                    Ok((stream, _peer)) => {
                                        let sessions = loop_sessions.clone();
                                        let client = http_client.clone();
                                        let gw_port = addr.port();
                                        tasks.spawn(async move {
                                            handle_connection(stream, gw_port, sessions, client).await;
                                        });
                                    }
                                    Err(e) => {
                                        log::warn!(
                                            target: "browser",
                                            "browser CSP gateway accept error: {e}"
                                        );
                                    }
                                }
                            }
                        }
                    }
                });
            },
        )
        .map_err(|e| format!("could not spawn browser CSP gateway thread: {e}"))?;

        Ok(Self {
            addr,
            sessions,
            shutdown,
        })
    }

    /// Returns the ephemeral loopback port the gateway is listening on.
    pub fn port(&self) -> u16 {
        self.addr.port()
    }

    /// Returns `http://127.0.0.1:<port>`.
    pub fn base_origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.addr.port())
    }

    /// Registers or updates `session_id` to proxy `target_url` and returns the
    /// internal gateway URL to load in the webview.
    ///
    /// `about:blank` is returned unchanged. Any non-loopback target URL is
    /// rejected via [`policy::check_loopback`].
    pub fn register_url(
        &self,
        session_id: &str,
        target_url: &str,
        sink: Option<EventSink>,
    ) -> Result<String, String> {
        let trimmed = target_url.trim();
        let parsed = policy::check_loopback(trimmed)?;
        if parsed.as_str() == "about:blank" {
            return Ok("about:blank".to_owned());
        }
        let upstream_origin = origin_string(&parsed)?;
        let token = {
            let mut table = self
                .sessions
                .write()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(existing) = table.by_id.get_mut(session_id) {
                let origin_changed = existing.upstream_origin != upstream_origin;
                if origin_changed {
                    let old_token = existing.token.clone();
                    let fresh_token = generate_session_token()?;
                    existing.token = fresh_token.clone();
                    existing.upstream_origin = upstream_origin.clone();
                    if sink.is_some() {
                        existing.sink = sink;
                    }
                    table.by_token.remove(&old_token);
                    table
                        .by_token
                        .insert(fresh_token.clone(), session_id.to_owned());
                    fresh_token
                } else {
                    if sink.is_some() {
                        existing.sink = sink;
                    }
                    existing.token.clone()
                }
            } else {
                let token = generate_session_token()?;
                table.by_token.insert(token.clone(), session_id.to_owned());
                table.by_id.insert(
                    session_id.to_owned(),
                    SessionEntry {
                        session_id: session_id.to_owned(),
                        token: token.clone(),
                        upstream_origin: upstream_origin.clone(),
                        sink,
                    },
                );
                token
            }
        };

        Ok(encode_gateway_url(self.addr.port(), &token, &parsed))
    }

    /// Removes `session_id` and invalidates its token.
    pub fn unregister(&self, session_id: &str) {
        let mut table = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(removed) = table.by_id.remove(session_id) {
            table.by_token.remove(&removed.token);
        }
    }

    /// Removes all registered sessions and invalidates all tokens.
    pub fn unregister_all(&self) {
        let mut table = self
            .sessions
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        table.by_id.clear();
        table.by_token.clear();
    }

    /// Returns `true` if `session_id` has an active registration in this gateway.
    pub fn has_session(&self, session_id: &str) -> bool {
        let table = self
            .sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        table.by_id.contains_key(session_id)
    }

    /// Returns `true` if `raw_url` targets this gateway's `127.0.0.1:<port>` origin.
    pub fn is_gateway_url(&self, raw_url: &str) -> bool {
        Url::parse(raw_url)
            .ok()
            .is_some_and(|parsed| is_gateway_origin(&parsed, self.addr.port()))
    }

    /// Translates an internal gateway URL back to the user-visible loopback
    /// URL. Non-gateway URLs are returned unchanged.
    pub fn to_display_url(&self, session_id: Option<&str>, raw_url: &str) -> String {
        let Ok(parsed) = Url::parse(raw_url) else {
            return raw_url.to_owned();
        };
        if !is_gateway_origin(&parsed, self.addr.port()) {
            return raw_url.to_owned();
        }
        if let Some((_token, origin, rest_path)) = parse_gateway_path(parsed.path()) {
            if policy::check_loopback(&origin).is_ok() {
                return reconstruct_url(&origin, &rest_path, parsed.query(), parsed.fragment());
            }
        }
        if let Some(sid) = session_id {
            let table = self
                .sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if let Some(entry) = table.by_id.get(sid) {
                return reconstruct_url(
                    &entry.upstream_origin,
                    parsed.path(),
                    parsed.query(),
                    parsed.fragment(),
                );
            }
        }
        raw_url.to_owned()
    }
}

fn push_loopback_host_sources(http_sources: &mut String, ws_sources: &mut String, host: &str) {
    use std::fmt::Write as _;
    for (buf, schemes) in [
        (http_sources, ["http", "https"]),
        (ws_sources, ["ws", "wss"]),
    ] {
        for scheme in schemes {
            if !buf.is_empty() {
                buf.push(' ');
            }
            let _ = write!(buf, "{scheme}://{host}:* {scheme}://{host}");
        }
    }
}

/// Builds the strict loopback-only `Content-Security-Policy` header injected on
/// every proxied response.
pub fn build_loopback_csp(upstream_host: Option<&str>, report_uri: Option<&str>) -> String {
    let mut http_sources = String::new();
    let mut ws_sources = String::new();
    for host in ["localhost", "127.0.0.1", "[::1]"] {
        push_loopback_host_sources(&mut http_sources, &mut ws_sources, host);
    }

    // If the upstream is another 127.0.0.0/8 loopback IP (e.g. 127.1.2.3),
    // include it explicitly since CSP has no CIDR syntax.
    if let Some(host) = upstream_host {
        if let Ok(ip) = host.parse::<Ipv4Addr>() {
            if ip.is_loopback() && ip != Ipv4Addr::LOCALHOST {
                push_loopback_host_sources(&mut http_sources, &mut ws_sources, &ip.to_string());
            }
        }
    }

    let mut policy = format!(
        "default-src 'self' {http_sources}; \
         script-src 'self' 'unsafe-inline' 'unsafe-eval' blob: {http_sources}; \
         style-src 'self' 'unsafe-inline' blob: {http_sources}; \
         img-src 'self' data: blob: {http_sources}; \
         font-src 'self' data: blob: {http_sources}; \
         media-src 'self' data: blob: {http_sources}; \
         connect-src 'self' data: blob: {http_sources} {ws_sources}; \
         form-action 'self' {http_sources}; \
         object-src 'none'"
    );

    if let Some(uri) = report_uri {
        if !uri.is_empty() && !uri.contains([';', '\r', '\n']) {
            policy.push_str(&format!("; report-uri {uri}"));
        }
    }
    policy
}

fn generate_session_token() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|e| format!("could not generate browser gateway session token: {e}"))?;
    let mut out = String::with_capacity(32);
    for b in bytes {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    Ok(out)
}

fn origin_string(url: &Url) -> Result<String, String> {
    let host = url
        .host_str()
        .ok_or_else(|| format!("{url:?} has no host"))?;
    match url.port() {
        Some(port) => Ok(format!("{}://{host}:{port}", url.scheme())),
        None => Ok(format!("{}://{host}", url.scheme())),
    }
}

fn encode_origin(origin: &str) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(origin.as_bytes())
}

fn decode_origin(encoded: &str) -> Option<String> {
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(encoded.as_bytes())
        .ok()?;
    String::from_utf8(bytes).ok()
}

fn encode_gateway_url(gw_port: u16, token: &str, target: &Url) -> String {
    let origin = origin_string(target).unwrap_or_default();
    let encoded_origin = encode_origin(&origin);
    let path = target.path();
    let path = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    };
    let mut out =
        format!("http://127.0.0.1:{gw_port}{GATEWAY_PREFIX}{token}/{encoded_origin}{path}");
    if let Some(query) = target.query() {
        out.push('?');
        out.push_str(query);
    }
    if let Some(fragment) = target.fragment() {
        out.push('#');
        out.push_str(fragment);
    }
    out
}

fn is_gateway_origin(url: &Url, gw_port: u16) -> bool {
    url.scheme() == "http"
        && url.host_str() == Some("127.0.0.1")
        && url.port_or_known_default() == Some(gw_port)
}

/// Parses `/__waylode_gw/<token>/<b64_origin>/<rest>` into `(token, decoded_origin, "/<rest>")`.
fn parse_gateway_path(path: &str) -> Option<(String, String, String)> {
    let after_prefix = path.strip_prefix(GATEWAY_PREFIX)?;
    let (token, after_token) = after_prefix.split_once('/')?;
    if token.is_empty() {
        return None;
    }
    let (encoded_origin, rest) = match after_token.split_once('/') {
        Some((enc, r)) => (enc, format!("/{r}")),
        None => (after_token, "/".to_owned()),
    };
    let origin = decode_origin(encoded_origin)?;
    Some((token.to_owned(), origin, rest))
}

/// Parses `/__waylode_gw/<token>/csp-report` and returns `<token>`.
fn parse_csp_report_path(path: &str) -> Option<&str> {
    let after_prefix = path.strip_prefix(GATEWAY_PREFIX)?;
    let (token, rest) = after_prefix.split_once('/')?;
    if !token.is_empty() && rest == "csp-report" {
        Some(token)
    } else {
        None
    }
}

fn reconstruct_url(
    origin: &str,
    path: &str,
    query: Option<&str>,
    fragment: Option<&str>,
) -> String {
    let mut out = String::with_capacity(origin.len() + path.len() + 16);
    out.push_str(origin.trim_end_matches('/'));
    if path.starts_with('/') {
        out.push_str(path);
    } else {
        out.push('/');
        out.push_str(path);
    }
    if let Some(q) = query {
        out.push('?');
        out.push_str(q);
    }
    if let Some(f) = fragment {
        out.push('#');
        out.push_str(f);
    }
    out
}

fn build_upstream_client() -> Result<reqwest::Client, String> {
    let mut root_store = rustls::RootCertStore::empty();
    let native_certs = rustls_native_certs::load_native_certs();
    for cert in native_certs.certs {
        let _ = root_store.add(cert);
    }
    let tls_config = rustls::ClientConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .map_err(|e| format!("could not configure TLS versions for browser gateway: {e}"))?
    .with_root_certificates(root_store)
    .with_no_client_auth();

    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .timeout(IO_TIMEOUT)
        .use_preconfigured_tls(tls_config)
        .build()
        .map_err(|e| format!("could not build browser gateway HTTP client: {e}"))
}

struct ParsedRequest {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body_prefix: Vec<u8>,
}

async fn read_request_head(stream: &mut TcpStream) -> Result<Option<ParsedRequest>, String> {
    let mut buf = Vec::with_capacity(2048);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() >= MAX_REQUEST_HEAD_BYTES {
            return Err("request headers exceed limit".into());
        }
        let n = tokio::time::timeout(IO_TIMEOUT, stream.read(&mut chunk))
            .await
            .map_err(|_| "timed out reading request headers".to_owned())?
            .map_err(|e| format!("read error: {e}"))?;
        if n == 0 {
            if buf.is_empty() {
                return Ok(None);
            }
            return Err("unexpected EOF while reading request headers".into());
        }
        buf.extend_from_slice(&chunk[..n]);
    };

    let head_str = std::str::from_utf8(&buf[..head_end - 4])
        .map_err(|_| "request headers are not valid UTF-8".to_owned())?;
    let mut lines = head_str.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| "missing HTTP request line".to_owned())?;
    let mut parts = request_line.split_whitespace();
    let method = parts
        .next()
        .ok_or_else(|| "missing HTTP method".to_owned())?
        .to_owned();
    let target = parts
        .next()
        .ok_or_else(|| "missing HTTP target".to_owned())?
        .to_owned();
    let _version = parts
        .next()
        .ok_or_else(|| "missing HTTP version".to_owned())?;

    let mut headers = Vec::new();
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| "malformed HTTP header line".to_owned())?;
        headers.push((name.trim().to_owned(), value.trim().to_owned()));
    }

    let body_prefix = buf[head_end..].to_vec();
    Ok(Some(ParsedRequest {
        method,
        target,
        headers,
        body_prefix,
    }))
}

async fn read_request_body(
    stream: &mut TcpStream,
    headers: &[(String, String)],
    prefix: Vec<u8>,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let is_chunked = header_values(headers, "transfer-encoding")
        .any(|v| v.to_ascii_lowercase().contains("chunked"));
    if is_chunked {
        return read_chunked_body(stream, prefix, max_bytes).await;
    }

    let content_length = header_values(headers, "content-length")
        .next()
        .and_then(|v| v.trim().parse::<usize>().ok())
        .unwrap_or(0);
    if content_length == 0 {
        return Ok(Vec::new());
    }
    if content_length > max_bytes {
        return Err("request body exceeds maximum allowed size".into());
    }
    let mut body = Vec::with_capacity(content_length);
    body.extend_from_slice(&prefix[..prefix.len().min(content_length)]);
    let mut chunk = [0u8; 8192];
    while body.len() < content_length {
        let remaining = content_length - body.len();
        let to_read = remaining.min(chunk.len());
        let n = tokio::time::timeout(IO_TIMEOUT, stream.read(&mut chunk[..to_read]))
            .await
            .map_err(|_| "timed out reading request body".to_owned())?
            .map_err(|e| format!("read body error: {e}"))?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&chunk[..n]);
    }
    Ok(body)
}

async fn read_chunked_body(
    stream: &mut TcpStream,
    mut buf: Vec<u8>,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut tmp = [0u8; 4096];
    let mut cursor = 0usize;

    loop {
        // Ensure we have the chunk-size line ending in \r\n.
        let line_end = loop {
            if let Some(rel) = buf[cursor..].windows(2).position(|w| w == b"\r\n") {
                break cursor + rel;
            }
            let n = tokio::time::timeout(IO_TIMEOUT, stream.read(&mut tmp))
                .await
                .map_err(|_| "timed out reading chunked body".to_owned())?
                .map_err(|e| format!("read chunked body error: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF in chunked body".into());
            }
            buf.extend_from_slice(&tmp[..n]);
            if buf.len() > max_bytes + 64 * 1024 {
                return Err("chunked request body exceeds limit".into());
            }
        };

        let size_line = std::str::from_utf8(&buf[cursor..line_end])
            .map_err(|_| "invalid chunk size line".to_owned())?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid chunk size {size_hex:?}"))?;
        cursor = line_end + 2;

        if chunk_size == 0 {
            break;
        }
        if out.len().saturating_add(chunk_size) > max_bytes {
            return Err("chunked request body exceeds maximum allowed size".into());
        }

        // Need chunk_size + 2 bytes (\r\n after chunk data).
        while buf.len() < cursor + chunk_size + 2 {
            let n = tokio::time::timeout(IO_TIMEOUT, stream.read(&mut tmp))
                .await
                .map_err(|_| "timed out reading chunk data".to_owned())?
                .map_err(|e| format!("read chunk data error: {e}"))?;
            if n == 0 {
                return Err("unexpected EOF in chunk data".into());
            }
            buf.extend_from_slice(&tmp[..n]);
        }

        out.extend_from_slice(&buf[cursor..cursor + chunk_size]);
        cursor += chunk_size + 2;
    }

    Ok(out)
}

fn header_values<'a>(
    headers: &'a [(String, String)],
    name: &'a str,
) -> impl Iterator<Item = &'a str> {
    headers
        .iter()
        .filter(move |(k, _)| k.eq_ignore_ascii_case(name))
        .map(|(_, v)| v.as_str())
}

fn extract_cookie_token(headers: &[(String, String)]) -> Option<String> {
    for cookie_hdr in header_values(headers, "cookie") {
        for pair in cookie_hdr.split(';') {
            let trimmed = pair.trim();
            if let Some((k, v)) = trimmed.split_once('=') {
                if k.trim() == SESSION_COOKIE_NAME && !v.trim().is_empty() {
                    return Some(v.trim().to_owned());
                }
            }
        }
    }
    None
}

fn strip_gateway_cookie(cookie_hdr: &str) -> Option<String> {
    let kept: Vec<&str> = cookie_hdr
        .split(';')
        .map(str::trim)
        .filter(|pair| {
            !pair.is_empty()
                && !pair
                    .split_once('=')
                    .is_some_and(|(k, _)| k.trim() == SESSION_COOKIE_NAME)
        })
        .collect();
    if kept.is_empty() {
        None
    } else {
        Some(kept.join("; "))
    }
}

fn extract_referer_gateway_info(
    headers: &[(String, String)],
    gw_port: u16,
) -> Option<(String, String)> {
    let referer = header_values(headers, "referer").next()?;
    let parsed = Url::parse(referer).ok()?;
    if !is_gateway_origin(&parsed, gw_port) {
        return None;
    }
    let (token, origin, _rest) = parse_gateway_path(parsed.path())?;
    Some((token, origin))
}

fn is_websocket_upgrade(headers: &[(String, String)]) -> bool {
    let has_upgrade_ws =
        header_values(headers, "upgrade").any(|v| v.eq_ignore_ascii_case("websocket"));
    let has_conn_upgrade = header_values(headers, "connection").any(|v| {
        v.split(',')
            .any(|tok| tok.trim().eq_ignore_ascii_case("upgrade"))
    });
    has_upgrade_ws && has_conn_upgrade
}

async fn write_simple_response(
    stream: &mut TcpStream,
    status: &str,
    content_type: &str,
    body: &[u8],
    csp: Option<&str>,
) {
    let mut head = format!("HTTP/1.1 {status}\r\n");
    if !content_type.is_empty() {
        head.push_str(&format!("Content-Type: {content_type}\r\n"));
    }
    if let Some(policy) = csp {
        head.push_str(&format!("Content-Security-Policy: {policy}\r\n"));
    }
    head.push_str("Cache-Control: no-store\r\n");
    if !status.starts_with("204") && !status.starts_with("304") {
        head.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");
    let _ = stream.write_all(head.as_bytes()).await;
    if !body.is_empty() && !status.starts_with("204") && !status.starts_with("304") {
        let _ = stream.write_all(body).await;
    }
    let _ = stream.flush().await;
}

struct ResolvedRoute {
    session_id: String,
    token: String,
    upstream_url: Url,
    upstream_origin: String,
    upstream_path_and_query: String,
    sink: Option<EventSink>,
    set_cookie: bool,
}

fn resolve_route(
    target: &str,
    headers: &[(String, String)],
    gw_port: u16,
    sessions: &Arc<RwLock<SessionTable>>,
) -> Result<ResolvedRoute, (&'static str, String)> {
    let (raw_path, raw_query) = match target.split_once('?') {
        Some((p, q)) => (p, Some(q)),
        None => (target, None),
    };

    if raw_path.starts_with(GATEWAY_PREFIX) {
        let Some((token, decoded_origin, rest_path)) = parse_gateway_path(raw_path) else {
            return Err(("403 Forbidden", "Invalid gateway path".into()));
        };

        let mut upstream_path_and_query = rest_path;
        if let Some(q) = raw_query {
            upstream_path_and_query.push('?');
            upstream_path_and_query.push_str(q);
        }

        let full_target = format!(
            "{}{}",
            decoded_origin.trim_end_matches('/'),
            upstream_path_and_query
        );
        let upstream_url = policy::check_loopback(&full_target).map_err(|why| {
            (
                "403 Forbidden",
                format!("Refused non-loopback target: {why}"),
            )
        })?;
        if upstream_url.as_str() == "about:blank" {
            return Err(("403 Forbidden", "Refused non-HTTP target".into()));
        }
        let canonical_origin =
            origin_string(&upstream_url).map_err(|why| ("403 Forbidden", why))?;

        let (session_id, sink) = {
            let table = sessions
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let Some(sid) = table.by_token.get(&token) else {
                return Err((
                    "403 Forbidden",
                    "Invalid or expired gateway session token".into(),
                ));
            };
            let Some(entry) = table.by_id.get(sid) else {
                return Err(("403 Forbidden", "Unknown gateway session".into()));
            };
            if entry.upstream_origin != canonical_origin {
                return Err((
                    "403 Forbidden",
                    "Gateway request origin does not match registered session origin".into(),
                ));
            }
            (entry.session_id.clone(), entry.sink.clone())
        };

        return Ok(ResolvedRoute {
            session_id,
            token,
            upstream_url,
            upstream_origin: canonical_origin,
            upstream_path_and_query,
            sink,
            set_cookie: true,
        });
    }

    // Root-relative subresource or WebSocket upgrade: authenticate via session
    // cookie or gateway Referer.
    let referer_info = extract_referer_gateway_info(headers, gw_port);
    let token = extract_cookie_token(headers)
        .or_else(|| referer_info.as_ref().map(|(t, _)| t.clone()))
        .ok_or((
            "403 Forbidden",
            "Missing browser gateway session token".to_owned(),
        ))?;

    let (session_id, session_origin, sink) = {
        let table = sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(sid) = table.by_token.get(&token) else {
            return Err((
                "403 Forbidden",
                "Invalid or expired gateway session token".into(),
            ));
        };
        let Some(entry) = table.by_id.get(sid) else {
            return Err(("403 Forbidden", "Unknown gateway session".into()));
        };
        (
            entry.session_id.clone(),
            entry.upstream_origin.clone(),
            entry.sink.clone(),
        )
    };

    // Always route root-relative requests to the session's registered upstream
    // origin so a forged Referer cannot pivot to another local service.
    let origin = session_origin;

    let upstream_path_and_query = if target.starts_with('/') {
        target.to_owned()
    } else {
        format!("/{target}")
    };
    let full_target = format!(
        "{}{}",
        origin.trim_end_matches('/'),
        upstream_path_and_query
    );
    let upstream_url = policy::check_loopback(&full_target).map_err(|why| {
        (
            "403 Forbidden",
            format!("Refused non-loopback target: {why}"),
        )
    })?;
    if upstream_url.as_str() == "about:blank" {
        return Err(("403 Forbidden", "Refused non-HTTP target".into()));
    }
    let canonical_origin = origin_string(&upstream_url).map_err(|why| ("403 Forbidden", why))?;

    Ok(ResolvedRoute {
        session_id,
        token,
        upstream_url,
        upstream_origin: canonical_origin,
        upstream_path_and_query,
        sink,
        set_cookie: false,
    })
}

async fn handle_connection(
    mut stream: TcpStream,
    gw_port: u16,
    sessions: Arc<RwLock<SessionTable>>,
    client: reqwest::Client,
) {
    let req = match read_request_head(&mut stream).await {
        Ok(Some(r)) => r,
        Ok(None) => return,
        Err(why) => {
            write_simple_response(
                &mut stream,
                "400 Bad Request",
                "text/plain",
                why.as_bytes(),
                None,
            )
            .await;
            return;
        }
    };

    let raw_path = req.target.split('?').next().unwrap_or(&req.target);

    // Handle local CSP violation reports posted by the webview's CSP engine.
    if req.method.eq_ignore_ascii_case("POST") {
        if let Some(token) = parse_csp_report_path(raw_path) {
            handle_csp_report(&mut stream, token, &req, &sessions).await;
            return;
        }
    }

    let route = match resolve_route(&req.target, &req.headers, gw_port, &sessions) {
        Ok(r) => r,
        Err((status, msg)) => {
            let csp = build_loopback_csp(None, None);
            write_simple_response(
                &mut stream,
                status,
                "text/plain; charset=utf-8",
                msg.as_bytes(),
                Some(&csp),
            )
            .await;
            return;
        }
    };

    if is_websocket_upgrade(&req.headers) {
        handle_websocket_upgrade(stream, req, route, gw_port).await;
        return;
    }

    handle_http_proxy(stream, req, route, gw_port, client).await;
}

async fn handle_csp_report(
    stream: &mut TcpStream,
    token: &str,
    req: &ParsedRequest,
    sessions: &Arc<RwLock<SessionTable>>,
) {
    let session = {
        let table = sessions
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        table
            .by_token
            .get(token)
            .and_then(|sid| table.by_id.get(sid))
            .map(|e| (e.session_id.clone(), e.sink.clone()))
    };
    let Some((session_id, sink)) = session else {
        write_simple_response(
            stream,
            "403 Forbidden",
            "text/plain",
            b"Invalid gateway session token",
            None,
        )
        .await;
        return;
    };

    let body = read_request_body(
        stream,
        &req.headers,
        req.body_prefix.clone(),
        MAX_CSP_REPORT_BYTES,
    )
    .await
    .unwrap_or_default();

    if let Some(sink) = sink {
        if let Some((directive, blocked_uri)) = parse_csp_report_payload(&body) {
            sink(PaneEvent {
                id: session_id,
                event: PageEvent::CspViolation {
                    directive: cap(&directive, 128),
                    blocked_uri: cap(&blocked_uri, MAX_URL_CHARS),
                },
            });
        }
    }

    write_simple_response(stream, "204 No Content", "", b"", None).await;
}

fn parse_csp_report_payload(body: &[u8]) -> Option<(String, String)> {
    let val: serde_json::Value = serde_json::from_slice(body).ok()?;
    let report = val.get("csp-report").unwrap_or(&val);
    let directive = report
        .get("effective-directive")
        .or_else(|| report.get("violated-directive"))
        .and_then(|v| v.as_str())
        .unwrap_or("default-src")
        .trim()
        .to_owned();
    let blocked_uri = report
        .get("blocked-uri")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_owned();
    if blocked_uri.is_empty() {
        return None;
    }
    Some((directive, blocked_uri))
}

async fn handle_websocket_upgrade(
    mut client_stream: TcpStream,
    req: ParsedRequest,
    route: ResolvedRoute,
    gw_port: u16,
) {
    // Re-validate upstream URL before opening the raw TCP tunnel.
    if policy::check_loopback(route.upstream_url.as_str()).is_err() {
        write_simple_response(
            &mut client_stream,
            "403 Forbidden",
            "text/plain",
            b"Refused WebSocket upgrade to non-loopback target",
            None,
        )
        .await;
        return;
    }

    if route.upstream_url.scheme() != "http" {
        write_simple_response(
            &mut client_stream,
            "502 Bad Gateway",
            "text/plain",
            b"TLS WebSocket upgrades to local HTTPS servers are not supported by the gateway",
            None,
        )
        .await;
        return;
    }

    let Some(host) = route.upstream_url.host_str() else {
        write_simple_response(
            &mut client_stream,
            "400 Bad Request",
            "text/plain",
            b"Missing upstream host",
            None,
        )
        .await;
        return;
    };
    let port = route.upstream_url.port_or_known_default().unwrap_or(80);
    let connect_host = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);

    let mut upstream_stream =
        match tokio::time::timeout(IO_TIMEOUT, TcpStream::connect((connect_host, port))).await {
            Ok(Ok(s)) => s,
            _ => {
                write_simple_response(
                    &mut client_stream,
                    "502 Bad Gateway",
                    "text/plain",
                    b"Could not connect to local WebSocket server",
                    None,
                )
                .await;
                return;
            }
        };

    let authority = match route.upstream_url.port() {
        Some(p) => format!("{host}:{p}"),
        None => host.to_owned(),
    };
    let gw_origin = format!("http://127.0.0.1:{gw_port}");

    let mut upgrade_req = format!(
        "{} {} HTTP/1.1\r\nHost: {}\r\n",
        req.method, route.upstream_path_and_query, authority
    );
    for (name, value) in &req.headers {
        if name.eq_ignore_ascii_case("host") {
            continue;
        }
        if name.eq_ignore_ascii_case("cookie") {
            if let Some(cleaned) = strip_gateway_cookie(value) {
                upgrade_req.push_str(&format!("Cookie: {cleaned}\r\n"));
            }
            continue;
        }
        if name.eq_ignore_ascii_case("origin") && value.eq_ignore_ascii_case(&gw_origin) {
            upgrade_req.push_str(&format!("Origin: {}\r\n", route.upstream_origin));
            continue;
        }
        upgrade_req.push_str(&format!("{name}: {value}\r\n"));
    }
    upgrade_req.push_str("\r\n");

    if upstream_stream
        .write_all(upgrade_req.as_bytes())
        .await
        .is_err()
    {
        return;
    }
    if !req.body_prefix.is_empty() && upstream_stream.write_all(&req.body_prefix).await.is_err() {
        return;
    }
    if upstream_stream.flush().await.is_err() {
        return;
    }

    // Read upstream handshake response head.
    let mut resp_buf = Vec::with_capacity(1024);
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(pos) = resp_buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if resp_buf.len() >= MAX_REQUEST_HEAD_BYTES {
            write_simple_response(
                &mut client_stream,
                "502 Bad Gateway",
                "text/plain",
                b"Upstream WebSocket handshake too large",
                None,
            )
            .await;
            return;
        }
        match tokio::time::timeout(IO_TIMEOUT, upstream_stream.read(&mut chunk)).await {
            Ok(Ok(0)) | Ok(Err(_)) | Err(_) => {
                write_simple_response(
                    &mut client_stream,
                    "502 Bad Gateway",
                    "text/plain",
                    b"Upstream WebSocket handshake failed",
                    None,
                )
                .await;
                return;
            }
            Ok(Ok(n)) => resp_buf.extend_from_slice(&chunk[..n]),
        }
    };

    let status_line = std::str::from_utf8(&resp_buf[..head_end])
        .ok()
        .and_then(|s| s.lines().next())
        .unwrap_or("");
    if !status_line.contains(" 101 ") && !status_line.ends_with(" 101") {
        // Non-101 response: refuse to tunnel.
        let csp = build_loopback_csp(route.upstream_url.host_str(), None);
        write_simple_response(
            &mut client_stream,
            "502 Bad Gateway",
            "text/plain",
            b"Upstream server rejected WebSocket upgrade",
            Some(&csp),
        )
        .await;
        return;
    }

    if client_stream.write_all(&resp_buf).await.is_err() {
        return;
    }
    let _ = client_stream.flush().await;

    let _ = tokio::io::copy_bidirectional(&mut client_stream, &mut upstream_stream).await;
}

async fn handle_http_proxy(
    mut client_stream: TcpStream,
    req: ParsedRequest,
    route: ResolvedRoute,
    gw_port: u16,
    client: reqwest::Client,
) {
    let report_uri = format!("{GATEWAY_PREFIX}{}/csp-report", route.token);
    let csp_header = build_loopback_csp(route.upstream_url.host_str(), Some(&report_uri));

    let method = match reqwest::Method::from_bytes(req.method.as_bytes()) {
        Ok(m) => m,
        Err(_) => {
            write_simple_response(
                &mut client_stream,
                "400 Bad Request",
                "text/plain",
                b"Unsupported HTTP method",
                Some(&csp_header),
            )
            .await;
            return;
        }
    };

    let body = match read_request_body(
        &mut client_stream,
        &req.headers,
        req.body_prefix,
        MAX_REQUEST_BODY_BYTES,
    )
    .await
    {
        Ok(b) => b,
        Err(why) => {
            write_simple_response(
                &mut client_stream,
                "400 Bad Request",
                "text/plain",
                why.as_bytes(),
                Some(&csp_header),
            )
            .await;
            return;
        }
    };

    let is_head = method == reqwest::Method::HEAD;
    let gw_origin = format!("http://127.0.0.1:{gw_port}");
    let mut upstream_req = client.request(method, route.upstream_url.clone());

    for (name, value) in &req.headers {
        let lower = name.to_ascii_lowercase();
        if lower == "host"
            || lower == "content-length"
            || HOP_BY_HOP_HEADERS.contains(&lower.as_str())
        {
            continue;
        }
        if lower == "cookie" {
            if let Some(cleaned) = strip_gateway_cookie(value) {
                upstream_req = upstream_req.header("cookie", cleaned);
            }
            continue;
        }
        if lower == "origin" && value.eq_ignore_ascii_case(&gw_origin) {
            upstream_req = upstream_req.header("origin", &route.upstream_origin);
            continue;
        }
        if lower == "referer" && value.starts_with(&gw_origin) {
            if let Ok(ref_url) = Url::parse(value) {
                if let Some((_tok, orig, rest)) = parse_gateway_path(ref_url.path()) {
                    let translated =
                        reconstruct_url(&orig, &rest, ref_url.query(), ref_url.fragment());
                    upstream_req = upstream_req.header("referer", translated);
                    continue;
                }
            }
        }
        upstream_req = upstream_req.header(name.as_str(), value.as_str());
    }

    if !body.is_empty() {
        upstream_req = upstream_req.body(body);
    }

    let upstream_resp = match upstream_req.send().await {
        Ok(r) => r,
        Err(e) => {
            let msg = format!("Upstream loopback server error: {e}");
            write_simple_response(
                &mut client_stream,
                "502 Bad Gateway",
                "text/plain; charset=utf-8",
                msg.as_bytes(),
                Some(&csp_header),
            )
            .await;
            return;
        }
    };

    let status = upstream_resp.status();
    let resp_headers = upstream_resp.headers().clone();

    // Validate redirects against policy::check_loopback and rewrite loopback
    // Location targets to remain inside the gateway.
    let mut rewritten_location: Option<String> = None;
    if status.is_redirection() {
        if let Some(loc_val) = resp_headers.get(reqwest::header::LOCATION) {
            let Ok(loc_str) = loc_val.to_str() else {
                write_simple_response(
                    &mut client_stream,
                    "403 Forbidden",
                    "text/plain",
                    b"Blocked redirect with invalid Location header",
                    Some(&csp_header),
                )
                .await;
                return;
            };
            let resolved = route
                .upstream_url
                .join(loc_str)
                .map_err(|e| format!("invalid redirect target {loc_str:?}: {e}"))
                .and_then(|u| policy::check_loopback(u.as_str()));
            match resolved {
                Ok(loopback_target)
                    if loopback_target.as_str() != "about:blank"
                        && origin_string(&loopback_target).as_deref()
                            == Ok(route.upstream_origin.as_str()) =>
                {
                    rewritten_location =
                        Some(encode_gateway_url(gw_port, &route.token, &loopback_target));
                }
                _ => {
                    if let Some(sink) = &route.sink {
                        sink(PaneEvent {
                            id: route.session_id.clone(),
                            event: PageEvent::Refused {
                                url: cap(loc_str, MAX_URL_CHARS),
                            },
                        });
                    }
                    let msg = format!(
                        "Blocked cross-origin or non-loopback redirect: {}",
                        cap(loc_str, 200)
                    );
                    write_simple_response(
                        &mut client_stream,
                        "403 Forbidden",
                        "text/plain; charset=utf-8",
                        msg.as_bytes(),
                        Some(&csp_header),
                    )
                    .await;
                    return;
                }
            }
        }
    }

    let upstream_content_length = resp_headers
        .get(reqwest::header::CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);

    let resp_body = if is_head
        || status == reqwest::StatusCode::NO_CONTENT
        || status == reqwest::StatusCode::NOT_MODIFIED
    {
        Vec::new()
    } else {
        match upstream_resp.bytes().await {
            Ok(b) => b.to_vec(),
            Err(e) => {
                let msg = format!("Error reading upstream response body: {e}");
                write_simple_response(
                    &mut client_stream,
                    "502 Bad Gateway",
                    "text/plain; charset=utf-8",
                    msg.as_bytes(),
                    Some(&csp_header),
                )
                .await;
                return;
            }
        }
    };

    let reason = status.canonical_reason().unwrap_or("");
    let mut head = format!("HTTP/1.1 {} {reason}\r\n", status.as_u16());

    for (name, value) in &resp_headers {
        let lower = name.as_str().to_ascii_lowercase();
        // Strip upstream CSP headers so the target server cannot widen allowed
        // origins to external hosts; strip hop-by-hop and Content-Length (we
        // write our own accurate Content-Length below).
        if lower == "content-security-policy"
            || lower == "content-security-policy-report-only"
            || lower == "content-length"
            || HOP_BY_HOP_HEADERS.contains(&lower.as_str())
        {
            continue;
        }
        if lower == "location" && rewritten_location.is_some() {
            continue;
        }
        if let Ok(val_str) = value.to_str() {
            head.push_str(&format!("{}: {val_str}\r\n", name.as_str()));
        }
    }

    if let Some(loc) = rewritten_location {
        head.push_str(&format!("Location: {loc}\r\n"));
    }

    // Always inject the strict loopback-only CSP header.
    head.push_str(&format!("Content-Security-Policy: {csp_header}\r\n"));

    if route.set_cookie {
        head.push_str(&format!(
            "Set-Cookie: {SESSION_COOKIE_NAME}={}; Path=/; HttpOnly; SameSite=Lax\r\n",
            route.token
        ));
    }

    if is_head {
        if let Some(cl) = upstream_content_length {
            head.push_str(&format!("Content-Length: {cl}\r\n"));
        }
    } else if status != reqwest::StatusCode::NO_CONTENT
        && status != reqwest::StatusCode::NOT_MODIFIED
    {
        head.push_str(&format!("Content-Length: {}\r\n", resp_body.len()));
    }
    head.push_str("Connection: close\r\n\r\n");

    if client_stream.write_all(head.as_bytes()).await.is_err() {
        return;
    }
    if !resp_body.is_empty() {
        let _ = client_stream.write_all(&resp_body).await;
    }
    let _ = client_stream.flush().await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener as StdListener;

    /// Tiny loopback HTTP test server that handles custom routes.
    fn spawn_upstream(
        handler: impl Fn(&str, &str, &str) -> (String, Vec<(String, String)>, Vec<u8>)
            + Send
            + Sync
            + 'static,
    ) -> u16 {
        let listener = StdListener::bind("127.0.0.1:0").expect("bind upstream");
        let port = listener.local_addr().unwrap().port();
        let handler = Arc::new(handler);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let handler = handler.clone();
                std::thread::spawn(move || {
                    let mut stream = stream;
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
                    let mut buf = Vec::new();
                    let mut tmp = [0u8; 4096];
                    let head_end = loop {
                        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            break i + 4;
                        }
                        match stream.read(&mut tmp) {
                            Ok(0) | Err(_) => return,
                            Ok(n) => buf.extend_from_slice(&tmp[..n]),
                        }
                    };
                    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
                    let mut first = head.lines().next().unwrap_or_default().split(' ');
                    let method = first.next().unwrap_or_default();
                    let path = first.next().unwrap_or_default();
                    let (status, headers, body) = handler(method, path, &head);
                    let mut resp = format!("HTTP/1.1 {status}\r\n");
                    for (k, v) in headers {
                        resp.push_str(&format!("{k}: {v}\r\n"));
                    }
                    resp.push_str(&format!(
                        "Content-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    ));
                    let _ = stream.write_all(resp.as_bytes());
                    let _ = stream.write_all(&body);
                });
            }
        });
        port
    }

    fn raw_http_get(port: u16, path: &str, extra_headers: &str) -> String {
        let mut s = std::net::TcpStream::connect(("127.0.0.1", port)).expect("connect gw");
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(
            s,
            "GET {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\n{extra_headers}Connection: close\r\n\r\n"
        )
        .unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    #[test]
    fn csp_policy_covers_all_required_directives_and_blocks_external_hosts() {
        let csp = build_loopback_csp(Some("127.1.2.3"), Some("/__waylode_gw/tok/csp-report"));
        for directive in [
            "default-src",
            "script-src",
            "style-src",
            "img-src",
            "font-src",
            "media-src",
            "connect-src",
            "form-action",
            "object-src 'none'",
            "report-uri /__waylode_gw/tok/csp-report",
        ] {
            assert!(csp.contains(directive), "missing {directive} in {csp}");
        }
        assert!(csp.contains("http://localhost:*"));
        assert!(csp.contains("http://127.0.0.1:*"));
        assert!(csp.contains("http://[::1]:*"));
        assert!(csp.contains("http://127.1.2.3:*"));
        let ws_scheme = "ws";
        assert!(csp.contains(&format!("{ws_scheme}://127.1.2.3:*")));
        assert!(csp.contains("data:"));
        assert!(csp.contains("blob:"));
        // Never allow wildcards or bare https:
        assert!(!csp.contains(" https: "));
        assert!(!csp.contains(" http: "));
        assert!(!csp.contains(" *"));
    }

    #[test]
    fn url_translation_round_trips_loopback_urls_and_preserves_about_blank() {
        let gw = Gateway::start().expect("start gateway");
        assert_eq!(
            gw.register_url("tab-1", "about:blank", None).unwrap(),
            "about:blank"
        );
        assert!(gw
            .register_url("tab-1", "https://example.com/", None)
            .is_err());

        for original in [
            "http://localhost:5173/app?foo=1#bar",
            "http://127.0.0.1:8080/",
            "http://[::1]:4000/nested/path",
        ] {
            let gw_url = gw.register_url("tab-1", original, None).unwrap();
            assert!(gw_url.starts_with(&format!("http://127.0.0.1:{}/__waylode_gw/", gw.port())));
            assert_eq!(gw.to_display_url(Some("tab-1"), &gw_url), original);
        }

        // Root-relative navigation on the gateway port resolves via session's upstream origin.
        let root_rel = format!("http://127.0.0.1:{}/other?x=2", gw.port());
        assert_eq!(
            gw.to_display_url(Some("tab-1"), &root_rel),
            "http://[::1]:4000/other?x=2"
        );
    }

    #[test]
    fn gateway_injects_csp_strips_upstream_csp_and_requires_session_token() {
        let upstream_port = spawn_upstream(|_method, path, _head| match path {
            "/index" => (
                "200 OK".into(),
                vec![
                    ("Content-Type".into(), "text/html; charset=utf-8".into()),
                    (
                        "Content-Security-Policy".into(),
                        "default-src * https://evil.example.com".into(),
                    ),
                    (
                        "Content-Security-Policy-Report-Only".into(),
                        "default-src *".into(),
                    ),
                ],
                b"<h1>hello</h1>".to_vec(),
            ),
            "/asset.js" => (
                "200 OK".into(),
                vec![("Content-Type".into(), "application/javascript".into())],
                b"console.log('ok');".to_vec(),
            ),
            _ => ("404 Not Found".into(), vec![], b"missing".to_vec()),
        });

        let gw = Gateway::start().expect("start gateway");
        let target = format!("http://127.0.0.1:{upstream_port}/index");
        let gw_url = gw.register_url("tab-1", &target, None).unwrap();
        let parsed = Url::parse(&gw_url).unwrap();

        // 1. Unauthenticated request without token is rejected with 403.
        let unauth = raw_http_get(gw.port(), "/index", "");
        assert!(unauth.starts_with("HTTP/1.1 403 Forbidden"), "{unauth}");

        // 2. Authenticated gateway request succeeds, strips upstream CSP, injects loopback CSP, sets cookie.
        let resp = raw_http_get(gw.port(), parsed.path(), "");
        assert!(resp.starts_with("HTTP/1.1 200 OK"), "{resp}");
        assert!(
            resp.contains("Content-Security-Policy: default-src 'self'"),
            "{resp}"
        );
        assert!(
            !resp.contains("evil.example.com"),
            "upstream CSP leaked: {resp}"
        );
        assert!(
            !resp.contains("Content-Security-Policy-Report-Only"),
            "{resp}"
        );
        assert!(resp.contains("Set-Cookie: __waylode_gw="), "{resp}");
        assert!(resp.ends_with("<h1>hello</h1>"), "{resp}");

        // Extract cookie and verify root-relative subresource succeeds with it.
        let cookie_line = resp
            .lines()
            .find(|l| l.starts_with("Set-Cookie: __waylode_gw="))
            .unwrap();
        let cookie_pair = cookie_line
            .strip_prefix("Set-Cookie: ")
            .unwrap()
            .split(';')
            .next()
            .unwrap();
        let asset_resp = raw_http_get(
            gw.port(),
            "/asset.js",
            &format!("Cookie: {cookie_pair}\r\n"),
        );
        assert!(asset_resp.starts_with("HTTP/1.1 200 OK"), "{asset_resp}");
        assert!(asset_resp.ends_with("console.log('ok');"), "{asset_resp}");

        // 3. Unregistering invalidates the token.
        gw.unregister("tab-1");
        let after_close = raw_http_get(gw.port(), parsed.path(), "");
        assert!(
            after_close.starts_with("HTTP/1.1 403 Forbidden"),
            "{after_close}"
        );
    }

    #[test]
    fn gateway_blocks_non_loopback_redirects_and_rewrites_loopback_redirects() {
        let upstream_port = spawn_upstream(|_method, path, _head| match path {
            "/to-evil" => (
                "302 Found".into(),
                vec![("Location".into(), "https://evil.example.com/phish".into())],
                vec![],
            ),
            "/to-local" => (
                "302 Found".into(),
                vec![("Location".into(), "/final".into())],
                vec![],
            ),
            _ => ("200 OK".into(), vec![], b"ok".to_vec()),
        });

        let gw = Gateway::start().expect("start gateway");
        let events: Arc<std::sync::Mutex<Vec<PaneEvent>>> = Arc::default();
        let sink_events = events.clone();
        let sink: EventSink = Arc::new(move |ev| sink_events.lock().unwrap().push(ev));

        let evil_gw = gw
            .register_url(
                "tab-r",
                &format!("http://127.0.0.1:{upstream_port}/to-evil"),
                Some(sink),
            )
            .unwrap();
        let evil_resp = raw_http_get(gw.port(), Url::parse(&evil_gw).unwrap().path(), "");
        assert!(
            evil_resp.starts_with("HTTP/1.1 403 Forbidden"),
            "{evil_resp}"
        );
        assert!(!evil_resp.contains("Location:"), "{evil_resp}");
        assert!(events.lock().unwrap().iter().any(
            |e| matches!(&e.event, PageEvent::Refused { url } if url.contains("evil.example.com"))
        ));

        let local_gw = gw
            .register_url(
                "tab-r",
                &format!("http://127.0.0.1:{upstream_port}/to-local"),
                None,
            )
            .unwrap();
        let local_resp = raw_http_get(gw.port(), Url::parse(&local_gw).unwrap().path(), "");
        assert!(local_resp.starts_with("HTTP/1.1 302 Found"), "{local_resp}");
        let loc_line = local_resp
            .lines()
            .find(|l| l.starts_with("Location: "))
            .expect("rewritten Location");
        assert!(loc_line.contains(&format!("http://127.0.0.1:{}/__waylode_gw/", gw.port())));
        assert!(loc_line.ends_with("/final"), "{loc_line}");
    }

    #[test]
    fn gateway_forwards_csp_violation_reports_to_session_sink() {
        let gw = Gateway::start().expect("start gateway");
        let events: Arc<std::sync::Mutex<Vec<PaneEvent>>> = Arc::default();
        let sink_events = events.clone();
        let sink: EventSink = Arc::new(move |ev| sink_events.lock().unwrap().push(ev));

        let gw_url = gw
            .register_url("tab-csp", "http://127.0.0.1:9999/", Some(sink))
            .unwrap();
        let parsed = Url::parse(&gw_url).unwrap();
        let token = parsed
            .path()
            .strip_prefix(GATEWAY_PREFIX)
            .unwrap()
            .split('/')
            .next()
            .unwrap();

        let payload = serde_json::json!({
            "csp-report": {
                "violated-directive": "connect-src",
                "effective-directive": "connect-src",
                "blocked-uri": "https://api.example.com/exfil"
            }
        })
        .to_string();

        let mut s = std::net::TcpStream::connect(("127.0.0.1", gw.port())).unwrap();
        write!(
            s,
            "POST {GATEWAY_PREFIX}{token}/csp-report HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nContent-Type: application/csp-report\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{payload}",
            gw.port(),
            payload.len()
        )
        .unwrap();
        let mut resp = String::new();
        s.read_to_string(&mut resp).unwrap();
        assert!(resp.starts_with("HTTP/1.1 204 No Content"), "{resp}");

        let recorded = events.lock().unwrap();
        assert!(recorded.iter().any(|e| {
            e.id == "tab-csp"
                && matches!(
                    &e.event,
                    PageEvent::CspViolation {
                        directive,
                        blocked_uri
                    } if directive == "connect-src" && blocked_uri == "https://api.example.com/exfil"
                )
        }));
    }

    #[test]
    fn gateway_tunnels_loopback_websocket_and_rejects_non_loopback_upgrade() {
        // Minimal loopback WebSocket echo server: replies 101 and echoes bytes.
        let ws_listener = StdListener::bind("127.0.0.1:0").expect("bind ws upstream");
        let ws_port = ws_listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut stream, _)) = ws_listener.accept() {
                let mut buf = [0u8; 2048];
                let _ = stream.read(&mut buf);
                let _ = write!(
                    stream,
                    "HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Accept: dummy\r\n\r\n"
                );
                let _ = stream.flush();
                let mut msg = [0u8; 64];
                if let Ok(n) = stream.read(&mut msg) {
                    let _ = stream.write_all(&msg[..n]);
                    let _ = stream.flush();
                }
            }
        });

        let gw = Gateway::start().expect("start gateway");
        let gw_url = gw
            .register_url("tab-ws", &format!("http://127.0.0.1:{ws_port}/hmr"), None)
            .unwrap();
        let parsed = Url::parse(&gw_url).unwrap();

        // 1. Valid loopback WebSocket upgrade tunnels bidirectionally.
        let mut s = std::net::TcpStream::connect(("127.0.0.1", gw.port())).unwrap();
        s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(
            s,
            "GET {} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\n\r\n",
            parsed.path(),
            gw.port()
        )
        .unwrap();
        let mut head = [0u8; 512];
        let n = s.read(&mut head).unwrap();
        let head_str = String::from_utf8_lossy(&head[..n]);
        assert!(
            head_str.starts_with("HTTP/1.1 101 Switching Protocols"),
            "{head_str}"
        );

        s.write_all(b"ping-hmr").unwrap();
        s.flush().unwrap();
        let mut echo = [0u8; 8];
        s.read_exact(&mut echo).unwrap();
        assert_eq!(&echo, b"ping-hmr");

        // 2. WebSocket upgrade targeting a non-loopback encoded origin is refused with 403.
        let token = parsed
            .path()
            .strip_prefix(GATEWAY_PREFIX)
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let evil_origin = encode_origin("https://evil.example.com");
        let mut s2 = std::net::TcpStream::connect(("127.0.0.1", gw.port())).unwrap();
        s2.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        write!(
            s2,
            "GET {GATEWAY_PREFIX}{token}/{evil_origin}/ws HTTP/1.1\r\nHost: 127.0.0.1:{}\r\nUpgrade: websocket\r\nConnection: Upgrade\r\nSec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==\r\nSec-WebSocket-Version: 13\r\nConnection: close\r\n\r\n",
            gw.port()
        )
        .unwrap();
        let mut resp2 = String::new();
        s2.read_to_string(&mut resp2).unwrap();
        assert!(resp2.starts_with("HTTP/1.1 403 Forbidden"), "{resp2}");
    }

    #[test]
    fn gateway_binds_session_to_registered_origin_and_rotates_token_on_origin_change() {
        let port_b = spawn_upstream(|_method, path, _head| match path {
            "/secret" => ("200 OK".into(), vec![], b"top-secret-b".to_vec()),
            _ => ("200 OK".into(), vec![], b"ok-b".to_vec()),
        });
        let port_a = spawn_upstream(move |_method, path, _head| match path {
            "/home" => ("200 OK".into(), vec![], b"hello-a".to_vec()),
            "/bounce-to-b" => (
                "302 Found".into(),
                vec![(
                    "Location".into(),
                    format!("http://127.0.0.1:{port_b}/secret"),
                )],
                vec![],
            ),
            _ => ("404 Not Found".into(), vec![], b"missing-a".to_vec()),
        });

        let gw = Gateway::start().expect("start gateway");
        let url_a = gw
            .register_url("tab-iso", &format!("http://127.0.0.1:{port_a}/home"), None)
            .unwrap();
        assert!(gw.has_session("tab-iso"));
        assert!(gw.is_gateway_url(&url_a));
        assert!(!gw.is_gateway_url(&format!("http://127.0.0.1:{port_a}/home")));

        let parsed_a = Url::parse(&url_a).unwrap();
        let token_a = parsed_a
            .path()
            .strip_prefix(GATEWAY_PREFIX)
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .to_owned();

        // 1. A valid request to registered origin A succeeds.
        let ok_a = raw_http_get(gw.port(), parsed_a.path(), "");
        assert!(ok_a.starts_with("HTTP/1.1 200 OK"), "{ok_a}");
        assert!(ok_a.ends_with("hello-a"), "{ok_a}");

        // 2. Using token A to request another loopback origin B is rejected with 403.
        let encoded_b = encode_origin(&format!("http://127.0.0.1:{port_b}"));
        let cross_origin_resp = raw_http_get(
            gw.port(),
            &format!("{GATEWAY_PREFIX}{token_a}/{encoded_b}/secret"),
            "",
        );
        assert!(
            cross_origin_resp.starts_with("HTTP/1.1 403 Forbidden"),
            "cross-origin gateway request must be blocked: {cross_origin_resp}"
        );
        assert!(!cross_origin_resp.contains("top-secret-b"));

        // 3. A root-relative request with a forged Referer pointing at origin B still routes to A.
        let forged_referer = format!(
            "Cookie: {SESSION_COOKIE_NAME}={token_a}\r\nReferer: http://127.0.0.1:{}{GATEWAY_PREFIX}{token_a}/{encoded_b}/\r\n",
            gw.port()
        );
        let root_rel_resp = raw_http_get(gw.port(), "/secret", &forged_referer);
        assert!(
            root_rel_resp.starts_with("HTTP/1.1 404 Not Found"),
            "forged Referer must not pivot to origin B: {root_rel_resp}"
        );
        assert!(!root_rel_resp.contains("top-secret-b"));

        // 4. An upstream 302 redirect from origin A to origin B is blocked with 403.
        let encoded_a = encode_origin(&format!("http://127.0.0.1:{port_a}"));
        let bounce_resp = raw_http_get(
            gw.port(),
            &format!("{GATEWAY_PREFIX}{token_a}/{encoded_a}/bounce-to-b"),
            "",
        );
        assert!(
            bounce_resp.starts_with("HTTP/1.1 403 Forbidden"),
            "cross-origin loopback redirect must be blocked: {bounce_resp}"
        );

        // 5. Explicitly re-registering the session on origin B rotates the token
        //    and invalidates the old token.
        let url_b = gw
            .register_url(
                "tab-iso",
                &format!("http://127.0.0.1:{port_b}/secret"),
                None,
            )
            .unwrap();
        let parsed_b = Url::parse(&url_b).unwrap();
        let token_b = parsed_b
            .path()
            .strip_prefix(GATEWAY_PREFIX)
            .unwrap()
            .split('/')
            .next()
            .unwrap()
            .to_owned();
        assert_ne!(token_a, token_b, "origin change must rotate session token");

        let stale_a = raw_http_get(gw.port(), parsed_a.path(), "");
        assert!(stale_a.starts_with("HTTP/1.1 403 Forbidden"), "{stale_a}");

        let ok_b = raw_http_get(gw.port(), parsed_b.path(), "");
        assert!(ok_b.starts_with("HTTP/1.1 200 OK"), "{ok_b}");
        assert!(ok_b.ends_with("top-secret-b"), "{ok_b}");
    }
}
