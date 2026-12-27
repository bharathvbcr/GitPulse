// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A minimal HTTP/1.1 client for talking to a local model server.
//!
//! It is deliberately small and deliberately restricted to loopback. GitPulse's
//! AI features are *local* features: the diff of a user's unpublished work is
//! about as sensitive as a payload gets, so the transport itself refuses to
//! address anything but `127.0.0.1`, `::1` or `localhost`, and speaks no TLS
//! because there is no remote host to authenticate. A misconfigured base URL
//! therefore fails as a refusal, never as a silent upload.
//!
//! It also means no new dependency: `std::net` is enough for JSON over
//! loopback, including the chunked responses llama.cpp-family servers send.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{IpAddr, SocketAddr, TcpStream, ToSocketAddrs};
use std::time::{Duration, Instant};

use crate::deadline::DeadlineStream;
use crate::listeners::{self, ListenerOwner};

/// Hard ceiling on a response body. A model server answering a completion in
/// gigabytes is a malfunction, and reading it into memory would make the
/// malfunction ours.
const MAX_BODY_BYTES: usize = 32 * 1024 * 1024;
const MAX_HEADER_BYTES: usize = 64 * 1024;

/// Ceiling for one framing line (status, header, chunk-size, trailer).
/// `read_line` has no bound of its own; without this cap a peer streaming
/// newline-less bytes allocates without limit.
const MAX_LINE_BYTES: usize = 16 * 1024;

/// Reads one CRLF-terminated framing line without ever buffering more than
/// [`MAX_LINE_BYTES`]. A short final line without a terminator is accepted
/// (EOF is a legitimate end for sloppy peers); anything longer is a fault.
fn read_line_capped<R: Read>(reader: &mut BufReader<R>) -> Result<String, String> {
    let mut bytes = Vec::new();
    reader
        .by_ref()
        .take(MAX_LINE_BYTES as u64)
        .read_until(b'\n', &mut bytes)
        .map_err(|e| format!("read failed: {e}"))?;
    if bytes.len() >= MAX_LINE_BYTES && !bytes.ends_with(b"\n") {
        return Err(format!(
            "framing line exceeds the {MAX_LINE_BYTES} byte cap"
        ));
    }
    String::from_utf8(bytes).map_err(|_| "non-UTF-8 byte in response framing".to_string())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Endpoint {
    pub host: String,
    pub port: u16,
    /// Path prefix from the base URL, without a trailing slash ("" or "/v1").
    pub prefix: String,
}

impl Endpoint {
    /// The base URL this endpoint was parsed from, normalised.
    pub fn base_url(&self) -> String {
        format!("http://{}:{}{}", self.host, self.port, self.prefix)
    }
}

/// Parses an OpenAI-compatible base URL, refusing anything not on loopback.
pub fn parse_base_url(base_url: &str) -> Result<Endpoint, String> {
    let trimmed = base_url.trim();
    let rest = match trimmed.split_once("://") {
        Some(("http", rest)) => rest,
        Some(("https", _)) => {
            return Err(
                "https is refused: Waylode only talks to a model server on this machine, \
                 where there is no remote identity to verify"
                    .into(),
            )
        }
        Some((scheme, _)) => return Err(format!("unsupported URL scheme '{}'", scheme)),
        None => trimmed,
    };

    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    if authority.contains('@') {
        return Err("credentials in the base URL are refused".into());
    }

    let (host, port) = split_host_port(authority)?;

    // Audit F10: the host lands verbatim in the `Host:` request header, so
    // it is validated exactly like the path — a space, CR/LF or any control
    // byte here is header smuggling, not a weird machine name. (Before this
    // check, `http://127.0.0.1\rX:80/` passed the loopback prefix test and
    // injected a header.)
    if host.bytes().any(|b| b <= 0x20 || b == 0x7f || b >= 0x80) {
        return Err(
            "base URL host contains spaces or control characters and would corrupt the request"
                .into(),
        );
    }

    let host_key = host
        .trim_start_matches('[')
        .trim_end_matches(']')
        .to_ascii_lowercase();
    // Parsed as an address, never matched as a string. `starts_with("127.")`
    // accepted `127.0.0.1.attacker.com` — a DNS name resolving wherever its
    // owner points it — which turned the loopback guarantee into a prefix
    // check and made a silent upload of unpublished work possible, the exact
    // outcome this transport exists to prevent.
    //
    // `is_loopback()` covers all of 127.0.0.0/8 and `::1` without admitting
    // anything that merely looks like them. "localhost" is kept by name
    // because that is what a model server is usually configured as; resolving
    // it elsewhere requires already having write access to the host's own
    // resolver configuration.
    let is_loopback = host_key == "localhost"
        || host_key
            .parse::<std::net::IpAddr>()
            .map(|ip| ip.is_loopback())
            .unwrap_or(false);
    if !is_loopback {
        return Err(format!(
            "'{}' is not a loopback address; Waylode's AI features only ever address a model \
             server running on this machine",
            host
        ));
    }

    if path.bytes().any(|b| b <= 0x20 || b == 0x7f || b >= 0x80) {
        return Err(
            "base URL path contains spaces or control characters and would corrupt the request"
                .into(),
        );
    }

    let prefix = path.trim_end_matches('/').to_string();
    Ok(Endpoint {
        host: host_key,
        port,
        prefix,
    })
}

fn split_host_port(authority: &str) -> Result<(String, u16), String> {
    if let Some(rest) = authority.strip_prefix('[') {
        // IPv6 literal: [::1]:11434
        let (host, tail) = rest
            .split_once(']')
            .ok_or_else(|| format!("malformed IPv6 authority '{}'", authority))?;
        let port = match tail.strip_prefix(':') {
            Some(p) => p
                .parse()
                .map_err(|_| format!("bad port in '{}'", authority))?,
            None => 80,
        };
        return Ok((host.to_string(), port));
    }
    match authority.rsplit_once(':') {
        Some((host, port)) => {
            let port = port
                .parse()
                .map_err(|_| format!("bad port in '{}'", authority))?;
            Ok((host.to_string(), port))
        }
        None => Ok((authority.to_string(), 80)),
    }
}

#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status: u16,
    pub body: String,
}

/// Audit F9: the lexical loopback check in [`parse_base_url`] is not enough —
/// a hostile or misconfigured resolver can answer `localhost` with any
/// address, so every candidate the resolver returns must itself be loopback
/// before this client connects. Pure decision core over the full resolution
/// result, so the allow/deny line is unit-testable without forcing DNS
/// off-loopback.
fn all_loopback(addrs: &[SocketAddr]) -> Result<(), String> {
    let offender = addrs.iter().find(|addr| !addr.ip().is_loopback());
    match offender {
        None => Ok(()),
        Some(addr) => Err(format!(
            "refusing non-loopback address {addr}: Waylode's AI features only ever address \
             a model server running on this machine"
        )),
    }
}

/// Single-address convenience over [`all_loopback`] for callers holding one
/// resolved candidate; the decision logic lives in the slice-level function.
#[cfg_attr(not(test), allow(dead_code))]
fn ensure_loopback(addr: SocketAddr) -> Result<(), String> {
    all_loopback(&[addr])
}

/// Connects to the first candidate that accepts, in resolver order, within
/// one overall `deadline`.
///
/// `localhost` commonly resolves to `::1` first while a model server such as
/// Ollama listens on IPv4 only; trying just the first address would refuse a
/// server that is running. Every candidate was already checked loopback, so
/// falling through widens nothing. A failure names each address tried.
fn connect_any(candidates: &[SocketAddr], deadline: Instant) -> Result<TcpStream, String> {
    if candidates.is_empty() {
        return Err("the name resolved to no address".into());
    }
    let mut failures = Vec::new();
    for addr in candidates {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            failures.push(format!("{addr}: timed out before it was tried"));
            break;
        }
        match TcpStream::connect_timeout(addr, remaining) {
            Ok(stream) => return Ok(stream),
            Err(e) => failures.push(format!("{addr}: {e}")),
        }
    }
    Err(failures.join("; "))
}

/// Whether a listener of this owner may receive what Waylode sends.
///
/// Loopback keeps the bytes on the machine, not within the user: while the
/// model server is down, any other local account can bind its port. So the
/// listener must be one of the user's own processes. `Unchecked` is Windows,
/// where socket owners are not inspected; `Unknown` (socket tables unreadable
/// or no listener found) refuses, because a check that could not run must not
/// read as one that passed.
fn listener_verdict(owner: &ListenerOwner, peer: SocketAddr) -> Result<(), String> {
    let at = format!("{}:{}", peer.ip(), peer.port());
    match owner {
        ListenerOwner::Ours(_) | ListenerOwner::Unchecked => Ok(()),
        ListenerOwner::NotOurs { uid } => {
            let who = match uid {
                Some(uid) => match username_for_uid(*uid) {
                    Some(name) => format!("owned by {name} (uid {uid})"),
                    None => format!("owned by uid {uid}"),
                },
                None => "owned by another account".to_string(),
            };
            Err(format!(
                "refusing to send to {at}: the listener on that port is not one of your own \
                 processes ({who}), so it could read your code. Nothing was sent. Run the model \
                 server as your own user (for a system service such as ollama.service, start \
                 `ollama serve` yourself) or use a different port."
            ))
        }
        ListenerOwner::Unknown => Err(format!(
            "refusing to send to {at}: could not confirm that the listener on that port is one \
             of your own processes (the system's socket tables were unreadable or showed no \
             listener there). Nothing was sent."
        )),
    }
}

/// The login name for `uid`, from `/etc/passwd`, for the refusal message.
#[cfg(unix)]
fn username_for_uid(uid: u32) -> Option<String> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    passwd.lines().find_map(|line| {
        let mut fields = line.split(':');
        let name = fields.next()?;
        let id: u32 = fields.nth(1)?.parse().ok()?;
        (id == uid).then(|| name.to_string())
    })
}

#[cfg(not(unix))]
fn username_for_uid(_uid: u32) -> Option<String> {
    None
}

/// Resolves, connects and then verifies who owns the listener on the other end,
/// before any byte is written.
///
/// The check runs on the established connection's peer address, as close to the
/// send as the platform allows. A connection that has not been accepted yet is
/// held by no process, so the socket tables cannot name it; the listener on the
/// port is what they can name (see [`listeners::listener_owner`]).
fn connect_verified(
    endpoint: &Endpoint,
    deadline: Instant,
    owner_of: &dyn Fn(IpAddr, u16) -> ListenerOwner,
) -> Result<TcpStream, String> {
    let candidates: Vec<SocketAddr> = (endpoint.host.as_str(), endpoint.port)
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {}:{}: {}", endpoint.host, endpoint.port, e))?
        .collect();
    // Verify EVERY resolved candidate, not just the one we connect to: a
    // resolver that answers "localhost" with 8.8.8.8 second in line is just
    // as much an exfiltration route as first.
    all_loopback(&candidates)?;
    let stream = connect_any(&candidates, deadline)
        .map_err(|e| format!("cannot reach {}: {}", endpoint.base_url(), e))?;
    let peer = stream.peer_addr().map_err(|e| {
        format!(
            "cannot identify the listener at {}: {e}",
            endpoint.base_url()
        )
    })?;
    all_loopback(&[peer])?;
    listener_verdict(&owner_of(peer.ip(), peer.port()), peer)?;
    Ok(stream)
}

/// Confirms that the listener at `endpoint` is one of the user's own processes,
/// for a caller that hands the address to another process to send to. The
/// connection is dropped unused, so the window before that process connects is
/// wider than for [`request`].
pub fn verify_listener(endpoint: &Endpoint, timeout: Duration) -> Result<(), String> {
    connect_verified(
        endpoint,
        Instant::now() + timeout,
        &listeners::listener_owner,
    )
    .map(drop)
}

/// One request/response round trip. `body` is JSON for a POST, `None` for GET.
/// Every request, the model listing included, goes only to a listener the user
/// owns (see [`listener_verdict`]).
pub fn request(
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    body: Option<&str>,
    timeout: Duration,
) -> Result<HttpResponse, String> {
    request_with(
        endpoint,
        method,
        path,
        body,
        timeout,
        &listeners::listener_owner,
    )
}

/// [`request`] with the listener-owner lookup injected, so a test can prove a
/// foreign listener is refused with nothing written to it.
fn request_with(
    endpoint: &Endpoint,
    method: &str,
    path: &str,
    body: Option<&str>,
    timeout: Duration,
    owner_of: &dyn Fn(IpAddr, u16) -> ListenerOwner,
) -> Result<HttpResponse, String> {
    let started = Instant::now();
    let stream = connect_verified(endpoint, started + timeout, owner_of)?;
    let _ = stream.set_nodelay(true);
    let mut bounded = DeadlineStream::new(stream, started + timeout);

    let full_path = format!("{}{}", endpoint.prefix, path);
    let mut head = format!(
        "{} {} HTTP/1.1\r\nHost: {}:{}\r\nConnection: close\r\nAccept: application/json\r\n\
         User-Agent: GitPulse/0.1 (local)\r\n",
        method, full_path, endpoint.host, endpoint.port
    );
    if let Some(payload) = body {
        head.push_str(&format!(
            "Content-Type: application/json\r\nContent-Length: {}\r\n",
            payload.len()
        ));
    }
    head.push_str("\r\n");

    bounded
        .write_all(head.as_bytes())
        .and_then(|_| {
            if let Some(payload) = body {
                bounded.write_all(payload.as_bytes())?;
            }
            bounded.flush()
        })
        .map_err(|e| format!("write to {} failed: {}", endpoint.base_url(), e))?;

    read_response(BufReader::new(bounded))
}

/// Reads a response off any reader, so the framing is testable without a socket.
pub fn read_response<R: Read>(mut reader: BufReader<R>) -> Result<HttpResponse, String> {
    let mut header_bytes = 0usize;
    let status_line = read_line_capped(&mut reader).map_err(|e| format!("no status line: {e}"))?;
    header_bytes += status_line.len();
    let status: u16 = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|c| c.parse().ok())
        .ok_or_else(|| format!("malformed status line: {}", status_line.trim()))?;

    let mut content_length: Option<usize> = None;
    let mut chunked = false;
    loop {
        let line = read_line_capped(&mut reader).map_err(|e| format!("malformed headers: {e}"))?;
        let n = line.len();
        if n == 0 {
            break;
        }
        header_bytes += n;
        if header_bytes > MAX_HEADER_BYTES {
            return Err("response headers past the 64 KiB cap".into());
        }
        let trimmed = line.trim_end_matches(['\r', '\n']);
        if trimmed.is_empty() {
            break;
        }
        if let Some((name, value)) = trimmed.split_once(':') {
            let name = name.trim().to_ascii_lowercase();
            let value = value.trim();
            match name.as_str() {
                "content-length" => content_length = value.parse().ok(),
                "transfer-encoding" if value.to_ascii_lowercase().contains("chunked") => {
                    chunked = true
                }
                _ => {}
            }
        }
    }

    let body = if chunked {
        read_chunked(&mut reader)?
    } else if let Some(len) = content_length {
        if len > MAX_BODY_BYTES {
            return Err(format!(
                "response body of {} bytes is past the {} byte cap",
                len, MAX_BODY_BYTES
            ));
        }
        let mut buf = vec![0u8; len];
        reader
            .read_exact(&mut buf)
            .map_err(|e| format!("short body: {}", e))?;
        buf
    } else {
        // No framing headers: the server closes the connection to end the body.
        let mut buf = Vec::new();
        reader
            .take((MAX_BODY_BYTES + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|e| format!("body read failed: {}", e))?;
        if buf.len() > MAX_BODY_BYTES {
            return Err(format!(
                "response body exceeded the {} byte cap",
                MAX_BODY_BYTES
            ));
        }
        buf
    };

    Ok(HttpResponse {
        status,
        body: String::from_utf8_lossy(&body).into_owned(),
    })
}

fn read_chunked<R: Read>(reader: &mut BufReader<R>) -> Result<Vec<u8>, String> {
    let mut body = Vec::new();
    loop {
        let size_line =
            read_line_capped(reader).map_err(|e| format!("malformed chunk size: {e}"))?;
        // EOF before the terminal `0` chunk is a cut-off stream, not the end of
        // a body: accepting it would hand a prefix to the caller as complete.
        if size_line.is_empty() {
            return Err("chunked body ended before its terminating chunk".into());
        }
        let size_token = size_line
            .trim()
            .split(';')
            .next()
            .unwrap_or("")
            .trim()
            .to_string();
        let size = usize::from_str_radix(&size_token, 16)
            .map_err(|_| format!("malformed chunk size '{}'", size_token))?;
        if size == 0 {
            // Consume the trailer section.
            loop {
                let trailer = read_line_capped(reader)?;
                if trailer.trim().is_empty() {
                    break;
                }
            }
            break;
        }
        if body.len() + size > MAX_BODY_BYTES {
            return Err(format!("chunked body past the {} byte cap", MAX_BODY_BYTES));
        }
        let mut chunk = vec![0u8; size];
        reader
            .read_exact(&mut chunk)
            .map_err(|e| format!("short chunk: {}", e))?;
        body.extend_from_slice(&chunk);
        let mut crlf = [0u8; 2];
        reader
            .read_exact(&mut crlf)
            .map_err(|e| format!("malformed chunk terminator: {e}"))?;
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use std::thread;

    #[test]
    fn parses_loopback_base_urls() {
        let e = parse_base_url("http://127.0.0.1:11434/v1").unwrap();
        assert_eq!(e.host, "127.0.0.1");
        assert_eq!(e.port, 11434);
        assert_eq!(e.prefix, "/v1");
        assert_eq!(e.base_url(), "http://127.0.0.1:11434/v1");

        let bare = parse_base_url("localhost:1234").unwrap();
        assert_eq!(bare.port, 1234);
        assert_eq!(bare.prefix, "");

        let v6 = parse_base_url("http://[::1]:8080/v1/").unwrap();
        assert_eq!(v6.host, "::1");
        assert_eq!(v6.prefix, "/v1");
    }

    #[test]
    fn refuses_anything_that_is_not_loopback() {
        for url in [
            "http://api.openai.com/v1",
            "https://127.0.0.1:11434/v1",
            "http://192.168.1.10:11434/v1",
            "http://user:pass@127.0.0.1:11434/v1",
        ] {
            assert!(
                parse_base_url(url).is_err(),
                "{} should have been refused",
                url
            );
        }
    }

    #[test]
    fn reads_content_length_bodies() {
        let raw = "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 13\r\n\r\n{\"ok\":true}\r\n";
        let res = read_response(BufReader::new(Cursor::new(raw.as_bytes().to_vec()))).unwrap();
        assert_eq!(res.status, 200);
        assert_eq!(res.body.trim(), "{\"ok\":true}");
    }

    #[test]
    fn reads_chunked_bodies() {
        let raw = "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n\
                   7\r\n{\"a\":1,\r\n6\r\n\"b\":2}\r\n0\r\n\r\n";
        let res = read_response(BufReader::new(Cursor::new(raw.as_bytes().to_vec()))).unwrap();
        assert_eq!(res.status, 200);
        assert_eq!(res.body, "{\"a\":1,\"b\":2}");
    }

    #[test]
    fn a_chunked_body_cut_off_before_its_last_chunk_is_an_error() {
        for raw in [
            // Cut at a chunk boundary: nothing says the body is over.
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"a\":1,\r\n",
            // Cut before the first chunk.
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n",
            // A blank line is not a terminating chunk.
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n7\r\n{\"a\":1,\r\n\r\n",
        ] {
            let result = read_response(BufReader::new(Cursor::new(raw.as_bytes().to_vec())));
            assert!(
                result.is_err(),
                "accepted a truncated body from {raw:?}: {result:?}"
            );
        }
    }

    /// `localhost` resolving `::1` first must not hide a server bound to IPv4.
    #[test]
    fn connect_any_falls_through_a_refused_first_address_to_a_listening_one() {
        let closed = std::net::TcpListener::bind("[::1]:0")
            .or_else(|_| std::net::TcpListener::bind("127.0.0.2:0"))
            .expect("bind a throwaway port");
        let dead = closed.local_addr().unwrap();
        drop(closed);
        crate::test_support::wait_refused(dead);
        let live = std::net::TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let live_addr = live.local_addr().unwrap();

        let stream = connect_any(&[dead, live_addr], Instant::now() + Duration::from_secs(5))
            .expect("the second address accepts");
        assert_eq!(stream.peer_addr().unwrap(), live_addr);
    }

    #[test]
    fn connect_any_names_every_address_it_tried_when_all_refuse() {
        let bind = || {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap();
            drop(listener);
            crate::test_support::wait_refused(addr);
            addr
        };
        let (a, b) = (bind(), bind());
        let error = connect_any(&[a, b], Instant::now() + Duration::from_secs(5))
            .expect_err("nothing listens");
        assert!(
            error.contains(&a.to_string()) && error.contains(&b.to_string()),
            "{error}"
        );
        assert!(connect_any(&[], Instant::now() + Duration::from_secs(1)).is_err());
    }

    #[test]
    fn reads_bodies_framed_only_by_close() {
        let raw = "HTTP/1.1 500 Internal Server Error\r\n\r\nboom";
        let res = read_response(BufReader::new(Cursor::new(raw.as_bytes().to_vec()))).unwrap();
        assert_eq!(res.status, 500);
        assert_eq!(res.body, "boom");
    }

    #[test]
    fn rejects_a_malformed_status_line() {
        let raw = "not-http\r\n\r\n";
        assert!(read_response(BufReader::new(Cursor::new(raw.as_bytes().to_vec()))).is_err());
    }

    /// Audit F9: the connect target is whatever the resolver returns, so the
    /// decision must cover EVERY resolved address. A loopback address in
    /// first position with a public address behind it used to be enough to
    /// pass the old single-address check.
    #[test]
    fn all_loopback_decides_on_every_resolved_address() {
        let v4 = |a: [u8; 4], port: u16| SocketAddr::from((std::net::Ipv4Addr::from(a), port));
        let v6 = |a: [u16; 8], port: u16| SocketAddr::from((std::net::Ipv6Addr::from(a), port));

        // All-loopback sets pass: 127/8, ::1, and mixed families.
        assert!(all_loopback(&[v4([127, 0, 0, 1], 11434)]).is_ok());
        assert!(all_loopback(&[v4([127, 9, 9, 9], 8080)]).is_ok());
        assert!(
            all_loopback(&[v4([127, 0, 0, 1], 1), v6([0, 0, 0, 0, 0, 0, 0, 1], 2)]).is_ok(),
            "::1 is loopback and must be allowed"
        );
        assert!(all_loopback(&[]).is_ok(), "nothing to refuse");

        // Any non-loopback candidate anywhere refuses — first, middle, last.
        for offenders in [
            vec![v4([8, 8, 8, 8], 53)],
            vec![v4([127, 0, 0, 1], 1), v4([192, 168, 1, 10], 11434)],
            vec![
                v4([127, 0, 0, 1], 1),
                v4([127, 0, 0, 2], 2),
                v6([0x2001, 0xdb8, 0, 0, 0, 0, 0, 1], 3),
            ],
        ] {
            let err = all_loopback(&offenders).expect_err("non-loopback candidate must refuse");
            assert!(
                err.contains("refusing non-loopback address"),
                "refusal must name the situation, got: {err}"
            );
            assert!(
                err.contains("only ever address"),
                "refusal must state the policy, got: {err}"
            );
        }
    }

    /// Regression (audit M1): framing lines were read with unbounded
    /// read_line, so a peer streaming newline-less bytes allocated without
    /// limit. Status, header and chunk-size lines must be capped.
    #[test]
    fn runaway_framing_lines_are_rejected_at_the_cap() {
        let runaway = vec![b'a'; MAX_LINE_BYTES * 4];

        let mut status_only = runaway.clone();
        status_only.truncate(MAX_LINE_BYTES * 2);
        let err = read_response(BufReader::new(Cursor::new(status_only))).unwrap_err();
        assert!(
            err.contains("cap"),
            "status line overrun must name the cap, got: {err}"
        );

        let header_overrun = format!(
            "HTTP/1.1 200 OK\r\nX-Long: {}\n",
            "b".repeat(MAX_LINE_BYTES * 2)
        );
        let err =
            read_response(BufReader::new(Cursor::new(header_overrun.into_bytes()))).unwrap_err();
        assert!(
            err.contains("cap"),
            "header overrun must name the cap, got: {err}"
        );

        let chunked_overrun = format!(
            "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{}\n",
            "f".repeat(MAX_LINE_BYTES * 2)
        );
        let err =
            read_response(BufReader::new(Cursor::new(chunked_overrun.into_bytes()))).unwrap_err();
        assert!(
            err.contains("cap"),
            "chunk-size overrun must name the cap, got: {err}"
        );
    }

    /// Regression (audit M3): per-read timeouts reset on every received byte,
    /// so a peer dribbling one byte at a time kept the transfer alive
    /// forever. The whole round trip must respect a single wall-clock
    /// deadline. The watchdog keeps this test from hanging against the old
    /// behavior; it panics instead of blocking the suite.
    #[test]
    fn overall_deadline_bounds_a_dribbling_server() {
        use std::net::TcpListener;
        use std::sync::mpsc;
        use std::time::Instant;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            if let Ok((sock, _)) = listener.accept() {
                let mut sock = sock;
                let pattern = b"HTTP/1.1 200 OK\r\n";
                let mut i = 0;
                loop {
                    use std::io::Write;
                    if sock
                        .write_all(&pattern[i % pattern.len()..i % pattern.len() + 1])
                        .is_err()
                    {
                        break;
                    }
                    i += 1;
                    thread::sleep(Duration::from_millis(15));
                }
            }
        });

        let endpoint = Endpoint {
            host: "127.0.0.1".into(),
            port: addr.port(),
            prefix: String::new(),
        };
        let (tx, rx) = mpsc::channel();
        let started = Instant::now();
        thread::spawn(move || {
            let result = request(&endpoint, "GET", "/", None, Duration::from_millis(400));
            let _ = tx.send((result, started.elapsed()));
        });
        match rx.recv_timeout(Duration::from_secs(3)) {
            Ok((_, elapsed)) => assert!(
                elapsed < crate::test_support::coverage_relaxed(Duration::from_secs(2)),
                "round trip took {:?}; the deadline did not bound it",
                elapsed
            ),
            Err(_) => panic!("request was still running after 3s: no overall deadline"),
        }
        server.join().ok();
    }

    /// The path portion of a base URL lands verbatim in the request head, so
    /// control characters there are request smuggling, not a weird folder.
    #[test]
    fn base_url_path_rejects_control_characters_and_spaces() {
        for url in [
            "http://127.0.0.1:11434/v1 HTTP/1.1",
            "http://127.0.0.1:11434/a\tb",
            "http://127.0.0.1:11434/x\r\nHost: evil",
            "http://127.0.0.1:11434/a\x08b",
            "http://127.0.0.1:11434/pa th",
        ] {
            assert!(
                parse_base_url(url).is_err(),
                "{url:?} smuggles into the request head and must be refused"
            );
        }
    }

    /// Regression (audit F10): the host lands verbatim in the `Host:` header
    /// but was never charset-validated — `127.0.0.1\r` passed the loopback
    /// prefix check and injected a header line. Hosts are validated like
    /// paths now.
    #[test]
    fn base_url_host_rejects_control_characters_and_whitespace() {
        for url in [
            // CR smuggling past the 127. loopback prefix.
            "http://127.0.0.1\rX-smuggled: y:11434/",
            "http://127.0.0.1\n.evil.example:11434/",
            // Whitespace in the authority.
            "http://local host:1234",
            "http://127.0.0.1\t:11434/",
            "http://[::1\x0b]:8080/",
        ] {
            let err = parse_base_url(url).expect_err(&format!(
                "{url:?} smuggles a Host header and must be refused"
            ));
            assert!(
                err.contains("host"),
                "refusal should name the host, got: {err}"
            );
        }
        // The clean forms these were derived from must still parse.
        assert!(parse_base_url("http://127.0.0.1:11434/").is_ok());
        assert!(parse_base_url("http://[::1]:8080/").is_ok());
    }

    /// Regression (audit F9): the lexical hostname check ran before DNS, so
    /// a resolver answering `localhost` with a public address would have
    /// been connected to. Every resolved candidate must pass an actual
    /// `is_loopback` check; factored into `ensure_loopback` so this is
    /// testable without forcing the OS resolver off-loopback.
    #[test]
    fn ensure_loopback_refuses_public_and_permits_loopback() {
        let err = ensure_loopback("8.8.8.8:80".parse().unwrap()).unwrap_err();
        assert!(
            err.contains("non-loopback"),
            "refusal must name the non-loopback address, got: {err}"
        );
        assert!(err.contains("8.8.8.8:80"), "got: {err}");

        assert!(ensure_loopback("127.0.0.1:1".parse().unwrap()).is_ok());
        assert!(ensure_loopback("[::1]:1".parse().unwrap()).is_ok());
        assert!(ensure_loopback("127.200.0.1:65535".parse().unwrap()).is_ok());
    }

    /// The connect path consults `ensure_loopback` for every candidate, not
    /// only the first: exercised here at the seam just below DNS by checking
    /// a mixed candidate list through the same helper `request` uses.
    #[test]
    fn every_resolved_candidate_must_be_loopback() {
        let mixed = [
            "127.0.0.1:11434".parse::<SocketAddr>().unwrap(),
            "8.8.8.8:53".parse::<SocketAddr>().unwrap(),
        ];
        let errs: Vec<String> = mixed
            .iter()
            .filter_map(|a| ensure_loopback(*a).err())
            .collect();
        assert_eq!(errs.len(), 1, "exactly the public candidate refuses");
        assert!(errs[0].contains("non-loopback"));
    }

    fn verdict_peer() -> SocketAddr {
        "127.0.0.1:11434".parse().unwrap()
    }

    /// The decision that closes the shared-host exfiltration route: only a
    /// listener of the user's own processes (or a platform that cannot tell)
    /// may be sent to; a foreign or unidentifiable one never is.
    #[test]
    fn only_the_users_own_listener_may_receive_a_request() {
        assert!(listener_verdict(&ListenerOwner::Ours(Some(42)), verdict_peer()).is_ok());
        assert!(listener_verdict(&ListenerOwner::Unchecked, verdict_peer()).is_ok());

        let foreign = listener_verdict(
            &ListenerOwner::NotOurs {
                uid: Some(4_242_424),
            },
            verdict_peer(),
        )
        .unwrap_err();
        assert!(
            foreign.contains("127.0.0.1:11434"),
            "names the port: {foreign}"
        );
        assert!(
            foreign.contains("not one of your own processes"),
            "{foreign}"
        );
        assert!(
            foreign.contains("uid 4242424"),
            "names the owner: {foreign}"
        );
        assert!(foreign.contains("Nothing was sent"), "{foreign}");

        let anonymous =
            listener_verdict(&ListenerOwner::NotOurs { uid: None }, verdict_peer()).unwrap_err();
        assert!(anonymous.contains("another account"), "{anonymous}");

        let unknown = listener_verdict(&ListenerOwner::Unknown, verdict_peer()).unwrap_err();
        assert!(unknown.contains("could not confirm"), "{unknown}");
    }

    /// A listener that is not the user's receives the connection and then
    /// nothing: the check runs on the connected socket, before the first write.
    /// The scanner is told the address the connection actually reached.
    #[test]
    fn a_foreign_listener_is_refused_before_any_byte_is_written() {
        use std::net::TcpListener;
        use std::sync::{Arc, Mutex};

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let addr = listener.local_addr().unwrap();
        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("the connection is made first");
            sock.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            let mut got = Vec::new();
            let _ = sock.read_to_end(&mut got);
            got
        });
        let endpoint = Endpoint {
            host: "127.0.0.1".into(),
            port: addr.port(),
            prefix: "/v1".into(),
        };
        let asked = Arc::new(Mutex::new(Vec::new()));
        let recorder = asked.clone();
        let err = request_with(
            &endpoint,
            "POST",
            "/chat/completions",
            Some("{\"messages\":[{\"content\":\"SECRET DIFF\"}]}"),
            Duration::from_secs(5),
            &move |ip, port| {
                recorder.lock().unwrap().push((ip, port));
                ListenerOwner::NotOurs { uid: Some(1001) }
            },
        )
        .expect_err("a foreign listener must be refused");
        assert!(err.contains("not one of your own processes"), "{err}");
        assert_eq!(
            *asked.lock().unwrap(),
            vec![(addr.ip(), addr.port())],
            "the scanner is asked about the connected peer, once"
        );
        let received = server.join().unwrap();
        assert!(
            received.is_empty(),
            "no bytes may reach it, got {received:?}"
        );
    }

    /// An unreadable socket table refuses as well: a check that could not run
    /// is not a check that passed.
    #[test]
    fn an_unidentifiable_listener_is_refused_too() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let endpoint = Endpoint {
            host: "127.0.0.1".into(),
            port,
            prefix: String::new(),
        };
        let err = request_with(
            &endpoint,
            "GET",
            "/models",
            None,
            Duration::from_secs(5),
            &|_, _| ListenerOwner::Unknown,
        )
        .expect_err("unknown owner must refuse");
        assert!(err.contains("could not confirm"), "{err}");
    }

    /// The real scanner, on a listener this process itself bound: accepted, and
    /// the request completes. Guards against the check refusing everything.
    #[test]
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    fn the_users_own_listener_is_accepted_by_the_real_scanner() {
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind loopback");
        let port = listener.local_addr().unwrap().port();
        let server = thread::spawn(move || {
            use std::io::Write;
            let (mut sock, _) = listener.accept().unwrap();
            let mut raw = Vec::new();
            let mut byte = [0u8; 1];
            while !raw.ends_with(b"\r\n\r\n") {
                if sock.read(&mut byte).unwrap_or(0) == 0 {
                    return;
                }
                raw.push(byte[0]);
            }
            let _ = sock
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
        });
        let endpoint = Endpoint {
            host: "127.0.0.1".into(),
            port,
            prefix: String::new(),
        };
        let res = request(&endpoint, "GET", "/models", None, Duration::from_secs(10))
            .expect("our own listener is accepted");
        assert_eq!((res.status, res.body.as_str()), (200, "ok"));
        server.join().unwrap();
    }
}
