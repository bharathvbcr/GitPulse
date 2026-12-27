// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The policy console: a page an administrator opens in their own browser to
//! write a `policy.json`, see what this machine enforces, and read the isolation
//! logs with more room than Settings has.
//!
//! It never changes this machine. A policy file has to belong to root, and
//! nothing here asks for that: the page hands over a checked file and the
//! commands that install it. So a request that got past every check below could
//! read the policy and the logs, and no more.
//!
//! - It listens on `127.0.0.1` only, on a port the system picks, only once
//!   someone opens it, and stops after [`IDLE`] without a request.
//! - The address carries a code that works once and expires after [`CODE_TTL`].
//!   The page trades it for a token it sends in a header: there is no cookie for
//!   another site to ride on.
//! - Launching a browser can show the address to other accounts in the process
//!   list until the page has used the code. On macOS it is opened without a
//!   command line, on Windows they cannot read one, and on Linux a code is
//!   refused from a client of another account.
//! - A `Host` other than its own address is refused, which stops a website that
//!   points its own name at this machine.

use crate::engine::campaign_formal::ct_eq_32;
use crate::enterprise_policy::{
    check_policy, load_enterprise_policy, locks::LOCKABLE, parse_policy, EnterprisePolicy,
    PolicyCheck, PINNABLE_CHANNELS,
};
use crate::enterprise_status::{current, EnterprisePolicyStatus};
use crate::isolation::effective::IsolationAudit;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::net::{Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};

const IDLE: Duration = Duration::from_secs(30 * 60);
const CODE_TTL: Duration = Duration::from_secs(120);
/// For a request to arrive whole. Short, so connections that say nothing do
/// not keep a browser waiting for a place.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// For the answer. Reading the logs can wait on the terminal host.
const ANSWER_TIMEOUT: Duration = Duration::from_secs(30);
const MAX_CONNECTIONS: usize = 64;
const MAX_HEAD_BYTES: usize = 16 * 1024;
/// As long as an installed policy may be.
const MAX_BODY_BYTES: usize = 1024 * 1024;
const MAX_CODES: usize = 8;
const MAX_TOKENS: usize = 16;
const AUDIT_ENTRIES: usize = 1024;

const PAGE: &str = include_str!("enterprise_console/console.html");
const SCRIPT: &str = include_str!("enterprise_console/console.js");
const STYLE: &str = include_str!("enterprise_console/console.css");

const HTML: &str = "text/html; charset=utf-8";
const JSON: &str = "application/json";

/// Reads the newest entries of the isolation logs.
pub type AuditSource = Box<dyn Fn(usize) -> Result<IsolationAudit, String> + Send + Sync>;

type Hash = [u8; 32];

fn hash(secret: &str) -> Hash {
    Sha256::digest(secret.as_bytes()).into()
}

fn new_secret() -> Result<String, String> {
    use std::fmt::Write as _;
    let mut bytes = [0u8; 32];
    getrandom::fill(&mut bytes).map_err(|e| format!("random bytes unavailable: {e}"))?;
    Ok(bytes.iter().fold(String::new(), |mut out, byte| {
        let _ = write!(out, "{byte:02x}");
        out
    }))
}

struct Access {
    codes: Vec<(Hash, Instant)>,
    tokens: Vec<Hash>,
    last_used: Instant,
    /// Set once, when it stops for lack of use: no address is handed out after.
    closed: bool,
}

struct Console {
    port: u16,
    idle: Duration,
    /// `None` where the process holds no sessions, so its logs would be empty.
    audit: Option<AuditSource>,
    /// Whether the address goes to a program on its command line, rather than
    /// to the person's terminal.
    launched: bool,
    access: Mutex<Access>,
}

impl Console {
    fn new(port: u16, idle: Duration, audit: Option<AuditSource>, launched: bool) -> Self {
        Self {
            port,
            idle,
            audit,
            launched,
            access: Mutex::new(Access {
                codes: Vec::new(),
                tokens: Vec::new(),
                last_used: Instant::now(),
                closed: false,
            }),
        }
    }

    fn access(&self) -> MutexGuard<'_, Access> {
        self.access.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn authority(&self) -> String {
        format!("127.0.0.1:{}", self.port)
    }

    /// An address that opens the console once, or `None` if it has stopped.
    fn address(&self) -> Result<Option<String>, String> {
        let code = new_secret()?;
        let mut access = self.access();
        if access.closed {
            return Ok(None);
        }
        let now = Instant::now();
        access.last_used = now;
        access.codes.retain(|(_, expires)| *expires > now);
        if access.codes.len() >= MAX_CODES {
            access.codes.remove(0);
        }
        access.codes.push((hash(&code), now + CODE_TTL));
        // After `#`, so the browser never sends it with the page request.
        Ok(Some(format!("http://{}/#{code}", self.authority())))
    }

    fn redeem(&self, code: &str) -> Result<Option<String>, String> {
        let token = new_secret()?;
        let given = hash(code);
        let mut access = self.access();
        let now = Instant::now();
        let Some(at) = access
            .codes
            .iter()
            .position(|(known, expires)| ct_eq_32(known, &given) && *expires > now)
        else {
            return Ok(None);
        };
        access.codes.remove(at);
        access.last_used = now;
        if access.tokens.len() >= MAX_TOKENS {
            access.tokens.remove(0);
        }
        access.tokens.push(hash(&token));
        Ok(Some(token))
    }

    fn admits(&self, token: &str) -> bool {
        let given = hash(token);
        let mut access = self.access();
        let known = access.tokens.iter().any(|known| ct_eq_32(known, &given));
        if known {
            access.last_used = Instant::now();
        }
        known
    }

    fn idle_at(&self) -> Instant {
        self.access().last_used + self.idle
    }

    fn close_if_idle(&self) -> bool {
        let mut access = self.access();
        if access.last_used + self.idle <= Instant::now() {
            access.closed = true;
        }
        access.closed
    }

    fn answer(&self, request: &Request) -> Response {
        let authority = self.authority();
        if request.header("host") != Some(authority.as_str()) {
            return Response::error(403, "this address is not the console's");
        }
        if let Some(origin) = request.header("origin") {
            if origin.strip_prefix("http://") != Some(authority.as_str()) {
                return Response::error(403, "another site cannot use the console");
            }
        }
        let method = request.method.as_str();
        match (method, request.path.as_str()) {
            ("GET", "/") => return Response::text(HTML, PAGE),
            ("GET", "/console.js") => {
                return Response::text("text/javascript; charset=utf-8", SCRIPT)
            }
            ("GET", "/console.css") => return Response::text("text/css; charset=utf-8", STYLE),
            ("POST", "/api/session") if request.other_account => {
                return Response::error(403, "this address was opened for another account")
            }
            ("POST", "/api/session") => return self.open_session(&request.body),
            _ => {}
        }
        let token = request
            .header("authorization")
            .and_then(|value| value.strip_prefix("Bearer "));
        if !token.is_some_and(|token| self.admits(token)) {
            return Response::error(401, "open the console again from Waylode");
        }
        match (method, request.path.as_str()) {
            ("GET", "/api/state") => Response::json(&self.state()),
            ("POST", "/api/check") => match std::str::from_utf8(&request.body) {
                Ok(text) => {
                    let parsed = parse_policy(text);
                    Response::json(&ConsoleCheck {
                        policy: parsed.as_ref().ok().cloned(),
                        check: check_policy(parsed),
                    })
                }
                Err(_) => Response::error(400, "the policy is not UTF-8 text"),
            },
            ("GET", "/api/audit") => match &self.audit {
                None => Response::error(404, "open the console from the app to see its logs"),
                Some(read) => match read(AUDIT_ENTRIES) {
                    Ok(audit) => Response::json(&audit),
                    Err(error) => Response::error(502, &error),
                },
            },
            _ => Response::error(404, "no such page"),
        }
    }

    fn open_session(&self, body: &[u8]) -> Response {
        #[derive(Deserialize)]
        struct Open {
            code: String,
        }
        let Ok(open) = serde_json::from_slice::<Open>(body) else {
            return Response::error(400, "expected a code");
        };
        match self.redeem(&open.code) {
            Ok(Some(token)) => Response::json(&json!({ "token": token })),
            Ok(None) => Response::error(
                401,
                "this address was already used or has expired; open the console again from Waylode",
            ),
            Err(error) => Response::error(500, &error),
        }
    }

    fn state(&self) -> ConsoleState {
        let status = current();
        ConsoleState {
            version: env!("CARGO_PKG_VERSION"),
            // A policy that is already installed is the one to replace, also when
            // it is not in the first place that is searched.
            install_path: status
                .path
                .clone()
                .or_else(|| status.searched_paths.first().cloned()),
            macos: cfg!(target_os = "macos"),
            windows: cfg!(windows),
            policy: load_enterprise_policy().loaded().cloned(),
            status,
            settings: LOCKABLE
                .iter()
                .map(|lockable| ConsoleSetting {
                    path: lockable.path,
                    label: lockable.label,
                    choices: lockable.choices(),
                })
                .collect(),
            features: crate::tool_config::known_features().collect(),
            channels: PINNABLE_CHANNELS,
            audit: self.audit.is_some(),
        }
    }
}

#[derive(Serialize)]
struct ConsoleSetting {
    path: &'static str,
    label: &'static str,
    /// The values a policy can lock it to. Empty for the list of features.
    choices: Vec<Value>,
}

#[derive(Serialize)]
struct ConsoleCheck {
    #[serde(flatten)]
    check: PolicyCheck,
    /// The policy as it would be read, to compare with the one in force.
    policy: Option<EnterprisePolicy>,
}

#[derive(Serialize)]
struct ConsoleState {
    version: &'static str,
    install_path: Option<String>,
    macos: bool,
    windows: bool,
    status: EnterprisePolicyStatus,
    /// The policy in force, to start an edit from.
    policy: Option<EnterprisePolicy>,
    settings: Vec<ConsoleSetting>,
    features: Vec<&'static str>,
    channels: &'static [&'static str],
    audit: bool,
}

#[derive(Debug, Default)]
struct Request {
    method: String,
    path: String,
    /// Names in lower case.
    headers: Vec<(String, String)>,
    body: Vec<u8>,
    /// It came from another account, and only this one was given the address.
    other_account: bool,
}

impl Request {
    /// A header's value; one sent twice counts as missing.
    fn header(&self, name: &str) -> Option<&str> {
        let mut values = self.headers.iter().filter(|(key, _)| key == name);
        let value = values.next()?;
        values.next().is_none().then_some(value.1.as_str())
    }

    fn parse_head(head: &str) -> Option<Self> {
        let mut lines = head.split("\r\n");
        let mut words = lines.next()?.split(' ');
        let (method, path, version) = (words.next()?, words.next()?, words.next()?);
        if words.next().is_some() || !version.starts_with("HTTP/1.") {
            return None;
        }
        let headers = lines
            .map(|line| {
                let (name, value) = line.split_once(':')?;
                Some((name.to_ascii_lowercase(), value.trim().to_owned()))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self {
            method: method.to_owned(),
            path: path.to_owned(),
            headers,
            ..Self::default()
        })
    }
}

struct Response {
    status: u16,
    content_type: &'static str,
    body: Vec<u8>,
}

impl Response {
    fn text(content_type: &'static str, body: &str) -> Self {
        Self {
            status: 200,
            content_type,
            body: body.as_bytes().to_vec(),
        }
    }

    fn json(value: &impl Serialize) -> Self {
        match serde_json::to_vec(value) {
            Ok(body) => Self {
                status: 200,
                content_type: JSON,
                body,
            },
            Err(error) => Self::error(500, &error.to_string()),
        }
    }

    fn error(status: u16, message: &str) -> Self {
        Self {
            status,
            content_type: JSON,
            body: json!({ "error": message }).to_string().into_bytes(),
        }
    }

    fn into_bytes(self) -> Vec<u8> {
        let reason = match self.status {
            200 => "OK",
            400 => "Bad Request",
            401 => "Unauthorized",
            403 => "Forbidden",
            404 => "Not Found",
            413 => "Content Too Large",
            502 => "Bad Gateway",
            _ => "Internal Server Error",
        };
        let mut out = format!(
            "HTTP/1.1 {} {reason}\r\n\
             Content-Type: {}\r\n\
             Content-Length: {}\r\n\
             Connection: close\r\n\
             Cache-Control: no-store\r\n\
             X-Content-Type-Options: nosniff\r\n\
             Referrer-Policy: no-referrer\r\n\
             Cross-Origin-Opener-Policy: same-origin\r\n\
             Cross-Origin-Resource-Policy: same-origin\r\n\
             Content-Security-Policy: default-src 'none'; script-src 'self'; style-src 'self'; \
             connect-src 'self'; base-uri 'none'; form-action 'none'; frame-ancestors 'none'\r\n\r\n",
            self.status,
            self.content_type,
            self.body.len()
        )
        .into_bytes();
        out.extend(self.body);
        out
    }
}

/// Reads one request. `Ok(Err(_))` is an answer to a request it does not take.
async fn read_request(stream: &mut TcpStream) -> std::io::Result<Result<Request, Response>> {
    let mut bytes = Vec::new();
    let head_end = loop {
        if let Some(at) = bytes.windows(4).position(|four| four == b"\r\n\r\n") {
            break at;
        }
        if bytes.len() > MAX_HEAD_BYTES {
            return Ok(Err(Response::error(
                413,
                "the request headers are too long",
            )));
        }
        if stream.read_buf(&mut bytes).await? == 0 {
            return Err(std::io::ErrorKind::UnexpectedEof.into());
        }
    };
    let bad = || Ok(Err(Response::error(400, "malformed request")));
    let Some(mut request) = std::str::from_utf8(&bytes[..head_end])
        .ok()
        .and_then(Request::parse_head)
    else {
        return bad();
    };
    let has = |name| request.headers.iter().any(|(key, _)| key == name);
    let length = match request.header("content-length").map(str::parse::<usize>) {
        Some(Ok(length)) if !has("transfer-encoding") => length,
        None if !has("content-length") && !has("transfer-encoding") => 0,
        _ => return bad(),
    };
    if length > MAX_BODY_BYTES {
        return Ok(Err(Response::error(413, "the policy is over 1 MiB")));
    }
    let mut body = bytes.split_off(head_end + 4);
    let already = body.len().min(length);
    body.resize(length, 0);
    stream.read_exact(&mut body[already..]).await?;
    request.body = body;
    Ok(Ok(request))
}

async fn connection(mut stream: TcpStream, client: SocketAddr, console: Arc<Console>) {
    // A browser that went away, or never finished asking, needs no answer.
    let Ok(Ok(request)) = tokio::time::timeout(READ_TIMEOUT, read_request(&mut stream)).await
    else {
        return;
    };
    let exchange = async {
        let response = match request {
            // Files are read and the terminal host is asked, so off this thread.
            Ok(mut request) => tokio::task::spawn_blocking(move || {
                request.other_account = console.launched
                    && request.path == "/api/session"
                    && crate::listeners::client_is_ours(client, console.port) == Some(false);
                console.answer(&request)
            })
            .await
            .unwrap_or_else(|_| Response::error(500, "the console failed on this request")),
            Err(refusal) => refusal,
        };
        stream.write_all(&response.into_bytes()).await?;
        stream.shutdown().await
    };
    let _ = tokio::time::timeout(ANSWER_TIMEOUT, exchange).await;
}

async fn serve(listener: TcpListener, console: Arc<Console>) {
    let mut connections = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            accepted = listener.accept(), if connections.len() < MAX_CONNECTIONS => match accepted {
                Ok((stream, client)) => {
                    connections.spawn(connection(stream, client, console.clone()));
                }
                Err(error) => {
                    log::warn!(target: "enterprise_console", "could not accept a connection: {error}");
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            },
            Some(_) = connections.join_next(), if !connections.is_empty() => {}
            () = tokio::time::sleep_until(console.idle_at().into()) => {
                if console.close_if_idle() {
                    return;
                }
            }
        }
    }
}

/// A console that is listening and not served yet.
fn bind(
    idle: Duration,
    audit: Option<AuditSource>,
    launched: bool,
) -> std::io::Result<(std::net::TcpListener, Arc<Console>)> {
    let listener = std::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
    listener.set_nonblocking(true)?;
    let port = listener.local_addr()?.port();
    Ok((
        listener,
        Arc::new(Console::new(port, idle, audit, launched)),
    ))
}

/// Serves on this thread until nobody has used it for its idle time.
fn run(listener: std::net::TcpListener, console: Arc<Console>) -> std::io::Result<()> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            serve(TcpListener::from_std(listener)?, console).await;
            Ok(())
        })
}

/// Starts the console, or uses the one that is running, and returns an address
/// that opens it once.
pub fn open(audit: Option<AuditSource>) -> Result<String, String> {
    static RUNNING: Mutex<Option<Arc<Console>>> = Mutex::new(None);
    let mut running = RUNNING.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(console) = running.as_ref() {
        if let Some(address) = console.address()? {
            return Ok(address);
        }
    }
    let failed = |error: std::io::Error| format!("Could not start the console: {error}");
    let (listener, console) = bind(IDLE, audit, true).map_err(failed)?;
    let address = console
        .address()?
        .ok_or("Could not start the console: it stopped at once")?;
    let served = console.clone();
    crate::supervisor::spawn_once("enterprise-console", "enterprise-console", move || {
        /// However serving ends, the next open starts a new console.
        struct Closed(Arc<Console>);
        impl Drop for Closed {
            fn drop(&mut self) {
                self.0.access().closed = true;
            }
        }
        let closed = Closed(served.clone());
        if let Err(error) = run(listener, served) {
            log::warn!(target: "enterprise_console", "the console stopped: {error}");
        }
        drop(closed);
    })
    .map_err(failed)?;
    *running = Some(console);
    Ok(address)
}

/// `wl policy console`: serves on this thread, and hands the address to `show`.
pub fn serve_here(show: impl FnOnce(&str)) -> Result<(), String> {
    let failed = |error: std::io::Error| format!("Could not start the console: {error}");
    let (listener, console) = bind(IDLE, None, false).map_err(failed)?;
    if let Some(address) = console.address()? {
        show(&address);
    }
    run(listener, console).map_err(failed)
}

#[cfg(test)]
#[path = "enterprise_console/tests.rs"]
mod tests;
