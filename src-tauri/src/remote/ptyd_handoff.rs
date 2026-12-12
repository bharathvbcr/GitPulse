//! Direct multi-client `waylode-ptyd` peer connections (Protocol 7).
//!
//! `waylode-ptyd` accepts concurrent peers with explicit [`ClientRole`]s:
//! * Desktop windows connect as [`ClientRole::Controller`].
//! * `wayloded --relay` and CLI inspectors connect as [`ClientRole::Observer`]
//!   (with `redact = true` for remote mobile streaming so secrets are masked on
//!   the host before bytes leave `waylode-ptyd`).
//!
//! Because controllers and observers coexist natively inside `waylode-ptyd`,
//! neither Desktop nor the daemon needs a takeover IPC, a post-FIN drain sleep,
//! or a bounded `Hello` retry loop.

#[cfg(unix)]
use crate::terminal::host::proto::{
    self, ClientRole, Envelope, Hello, HostFrame, Request, PROTOCOL,
};
#[cfg(unix)]
use crate::terminal::TerminalListing;
#[cfg(unix)]
use std::io::BufReader;
#[cfg(unix)]
use std::net::Shutdown;
#[cfg(unix)]
use std::os::unix::net::UnixStream;
#[cfg(unix)]
use std::path::Path;
#[cfg(unix)]
use std::sync::{Arc, Mutex};
#[cfg(unix)]
use std::time::{Duration, Instant};

/// Successful result of connecting a peer directly to `waylode-ptyd`.
#[cfg(unix)]
#[derive(Debug)]
pub struct PeerConnectResult {
    pub stream: UnixStream,
    pub hello: Hello,
    pub role: ClientRole,
    pub redact: bool,
    pub elapsed: Duration,
}

/// Daemon-side holder of a persistent [`ClientRole::Observer`] link to
/// `waylode-ptyd`. Desktop controllers connect independently without displacing
/// or interrupting this observer connection.
#[derive(Default)]
pub struct PtydPeerCoordinator {
    #[cfg(unix)]
    state: Arc<Mutex<DaemonObserverState>>,
}

#[cfg(unix)]
#[derive(Default)]
struct DaemonObserverState {
    link: Option<UnixStream>,
    redact: bool,
}

impl PtydPeerCoordinator {
    pub fn new() -> Self {
        Self::default()
    }

    #[cfg(unix)]
    pub fn holds_observer_link(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .link
            .is_some()
    }

    #[cfg(unix)]
    pub fn is_redacted(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .redact
    }

    /// Connects the daemon directly to `waylode-ptyd` as a read-only
    /// [`ClientRole::Observer`]. Succeeds concurrently alongside any active
    /// Desktop [`ClientRole::Controller`].
    #[cfg(unix)]
    pub fn daemon_attach_observer(
        &self,
        socket_path: &Path,
        build_version: &str,
        redact: bool,
        timeout: Duration,
    ) -> Result<Hello, String> {
        {
            let guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if guard.link.is_some() {
                return Err("daemon already holds a waylode-ptyd observer link".into());
            }
        }

        let (stream, hello) = connect_peer_once(
            socket_path,
            build_version,
            ClientRole::Observer,
            redact,
            timeout,
        )?;
        let mut guard = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        guard.link = Some(stream);
        guard.redact = redact;
        Ok(hello)
    }

    /// Gracefully closes the daemon's observer link if one is open.
    #[cfg(unix)]
    pub fn daemon_disconnect(&self) -> bool {
        let prior = {
            let mut guard = self
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            guard.redact = false;
            guard.link.take()
        };
        if let Some(stream) = prior {
            let _ = stream.shutdown(Shutdown::Both);
            drop(stream);
            true
        } else {
            false
        }
    }
}

/// Connects a Desktop window directly to `waylode-ptyd` as a
/// [`ClientRole::Controller`] with zero takeover IPC, zero drain sleep, and
/// zero retry loop.
#[cfg(unix)]
pub fn connect_desktop_controller(
    socket_path: &Path,
    build_version: &str,
    io_timeout: Duration,
) -> Result<PeerConnectResult, String> {
    let started = Instant::now();
    let (stream, hello) = connect_peer_once(
        socket_path,
        build_version,
        ClientRole::Controller,
        false,
        io_timeout,
    )?;
    Ok(PeerConnectResult {
        stream,
        hello,
        role: ClientRole::Controller,
        redact: false,
        elapsed: started.elapsed(),
    })
}

/// Connects `wayloded --relay` directly to `waylode-ptyd` as a host-redacted
/// [`ClientRole::Observer`].
#[cfg(unix)]
pub fn connect_redacted_observer(
    socket_path: &Path,
    build_version: &str,
    io_timeout: Duration,
) -> Result<PeerConnectResult, String> {
    let started = Instant::now();
    let (stream, hello) = connect_peer_once(
        socket_path,
        build_version,
        ClientRole::Observer,
        true,
        io_timeout,
    )?;
    Ok(PeerConnectResult {
        stream,
        hello,
        role: ClientRole::Observer,
        redact: true,
        elapsed: started.elapsed(),
    })
}

/// Connects to `socket_path`, sends `Request::HelloPeer` with the requested
/// [`ClientRole`] and `redact` setting, and validates the reply.
#[cfg(unix)]
pub fn connect_peer_once(
    socket_path: &Path,
    build_version: &str,
    role: ClientRole,
    redact: bool,
    timeout: Duration,
) -> Result<(UnixStream, Hello), String> {
    let mut stream = UnixStream::connect(socket_path)
        .map_err(|e| format!("connect {}: {e}", socket_path.display()))?;
    stream
        .set_read_timeout(Some(timeout))
        .map_err(|e| format!("set read timeout: {e}"))?;
    stream
        .set_write_timeout(Some(timeout))
        .map_err(|e| format!("set write timeout: {e}"))?;

    let envelope = Envelope {
        id: 1,
        request: Request::HelloPeer {
            protocol: PROTOCOL,
            build: build_version.to_string(),
            role,
            redact,
        },
    };
    proto::write_frame(&mut stream, &envelope, &[])
        .map_err(|e| format!("write hello_peer frame: {e}"))?;

    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|e| format!("clone ptyd stream: {e}"))?,
    );
    let Some((header, _payload)) =
        proto::read_frame(&mut reader).map_err(|e| format!("read hello_peer reply: {e}"))?
    else {
        return Err("unexpected EOF while awaiting ptyd hello_peer reply".into());
    };
    let frame: HostFrame =
        proto::decode(&header).map_err(|e| format!("decode hello_peer reply: {e}"))?;
    match frame {
        HostFrame::Reply {
            id: 1,
            ok: Some(val),
            error: None,
        } => {
            let hello: Hello =
                serde_json::from_value(val).map_err(|e| format!("parse Hello payload: {e}"))?;
            if hello.protocol != PROTOCOL {
                return Err(format!(
                    "ptyd protocol mismatch: expected {PROTOCOL}, got {}",
                    hello.protocol
                ));
            }
            let _ = stream.set_read_timeout(None);
            Ok((stream, hello))
        }
        HostFrame::Reply {
            error: Some(reason),
            ..
        } => Err(reason),
        other => Err(format!(
            "unexpected ptyd frame during hello_peer: {other:?}"
        )),
    }
}

/// Connects briefly as an observer and lists active sessions on `socket_path`.
#[cfg(unix)]
pub fn list_sessions_as_observer(
    socket_path: &Path,
    build_version: &str,
    timeout: Duration,
) -> Result<Vec<TerminalListing>, String> {
    let (mut stream, _hello) = connect_peer_once(
        socket_path,
        build_version,
        ClientRole::Observer,
        false,
        timeout,
    )?;
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let req_id = 2u64;
    proto::write_frame(
        &mut stream,
        &Envelope {
            id: req_id,
            request: Request::List,
        },
        &[],
    )
    .map_err(|e| format!("write list frame: {e}"))?;

    let mut reader = BufReader::new(
        stream
            .try_clone()
            .map_err(|e| format!("clone ptyd stream: {e}"))?,
    );
    let frame_res = proto::read_frame(&mut reader);
    let _ = stream.shutdown(Shutdown::Both);

    let Some((header, _payload)) = frame_res.map_err(|e| format!("read list reply: {e}"))? else {
        return Err("unexpected EOF reading waylode-ptyd session list".into());
    };
    let frame: HostFrame = proto::decode(&header).map_err(|e| format!("decode list reply: {e}"))?;
    match frame {
        HostFrame::Reply {
            id,
            ok: Some(val),
            error: None,
        } if id == req_id => {
            serde_json::from_value(val).map_err(|e| format!("parse ptyd session list: {e}"))
        }
        HostFrame::Reply {
            error: Some(reason),
            ..
        } => Err(reason),
        other => Err(format!("unexpected ptyd reply: {other:?}")),
    }
}
