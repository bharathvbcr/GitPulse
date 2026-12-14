//! `waylode-ptyd connect` — stdio <-> local `waylode-ptyd` Unix socket bridge.
//!
//! Enables remote transports (`ssh box waylode-ptyd connect`, `--via` jump
//! hosts, `wsl.exe`, `kubectl exec`, `docker exec`) to speak the exact same
//! multi-client `waylode-ptyd` protocol over stdin/stdout pipes without
//! requiring `tmux`.
//!
//! Protocol properties preserved end-to-end:
//! - **Dual wire support:** length-prefixed binary frames (`proto::read_frame` /
//!   `proto::write_frame`) AND plain NDJSON handshakes/frames (with optional
//!   base64 `payload_b64` or UTF-8 `payload` for raw bytes).
//! - **MOTD banner skipping:** leading non-protocol banner lines emitted by
//!   remote shells/SSH servers are skipped deterministically up to a strict
//!   byte/line ceiling before locking onto Framed or NDJSON mode.
//! - **Same-UID enforcement:** validates the local `waylode-ptyd` socket peer
//!   UID (`getpeereid` / `SO_PEERCRED`) before forwarding a single byte.
//! - **Role confinement:** `--role observer` enforces [`ClientRole::Observer`]
//!   even if the remote peer sends a legacy `hello` or tries to `set_role` to
//!   `controller`, preventing remote observers from resizing desktop PTYs
//!   (`herdr-core#69`).
//! - **`AUTOMATIC_INPUT` preservation:** `Request::Write { flags, .. }`
//!   bitflags cross both framed and NDJSON modes verbatim.
//! - **Clean EOF teardown:** half-closes the socket write side on stdin EOF so
//!   in-flight replies flush cleanly before exit.

use super::proto::{
    self, CapabilityFlags, ClientRole, Envelope, HostFrame, Request, MAX_HEADER_BYTES,
    MAX_PAYLOAD_BYTES, PROTOCOL,
};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::Shutdown;
use std::os::unix::io::{AsRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

pub use waylode_ptyd_proto::{WireFormat, MAX_MOTD_SKIP_BYTES, MAX_MOTD_SKIP_LINES};

/// Configuration for `waylode-ptyd connect`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectConfig {
    /// Host directory containing `ptyd-v{PROTOCOL}.sock`.
    pub dir: PathBuf,
    /// Connection role enforced on this bridge (`Controller` or `Observer`).
    pub role: ClientRole,
    /// Capability mask ceiling enforced on this bridge. Capabilities beyond
    /// this mask (or beyond `role`'s ceiling) always fail closed.
    pub capabilities: CapabilityFlags,
    /// Wire format expected on stdio (`Auto` detects framed vs NDJSON).
    pub format: WireFormat,
}

/// NDJSON request line accepted from stdin when speaking plain NDJSON mode.
pub type NdjsonRequest = waylode_ptyd_proto::NdjsonRequest<
    Box<crate::terminal::SpawnRequest>,
    crate::terminal::AgentSessionMeta,
>;

/// NDJSON response/event line written to stdout when speaking plain NDJSON mode.
pub type NdjsonHostFrame = waylode_ptyd_proto::NdjsonHostFrame<
    crate::terminal::TerminalLossPayload,
    proto::WireNotice,
    proto::WireEnded,
>;

/// Detected stdio wire mode plus the first already-read frame (if any).
pub type DetectedFirstFrame = waylode_ptyd_proto::DetectedFirstFrame<
    Box<crate::terminal::SpawnRequest>,
    crate::terminal::AgentSessionMeta,
>;

/// Parses a single NDJSON line into an [`Envelope`] and raw payload bytes.
pub fn parse_ndjson_request_line(line: &str) -> io::Result<(Envelope, Vec<u8>)> {
    waylode_ptyd_proto::parse_ndjson_request_line(line)
}

/// Encodes a [`HostFrame`] and raw payload as one NDJSON line (terminated with `\n`).
pub fn write_ndjson_host_frame(
    out: &mut impl Write,
    frame: HostFrame,
    payload: &[u8],
) -> io::Result<()> {
    waylode_ptyd_proto::write_ndjson_host_frame(out, frame, payload)
}

/// Reads from `reader`, skipping any leading MOTD/banner lines (up to
/// [`MAX_MOTD_SKIP_LINES`] / [`MAX_MOTD_SKIP_BYTES`]), and detects whether the
/// peer speaks length-prefixed binary frames or NDJSON.
pub fn skip_motd_and_read_first(
    reader: &mut impl BufRead,
    requested: WireFormat,
) -> io::Result<DetectedFirstFrame> {
    waylode_ptyd_proto::skip_motd_and_read_first(reader, requested)
}

/// Outcome of applying the bridge's capability confinement policy to an inbound request.
#[derive(Debug, PartialEq, Eq)]
pub enum ConfinementDecision {
    /// Forward the (possibly capability-confined) envelope to the local `waylode-ptyd` daemon.
    Forward(Envelope),
    /// Reject locally and reply directly to the stdio peer with an error frame.
    RejectLocally { id: u64, error: String },
}

/// Enforces `bridge_role` and `bridge_caps` on every request crossing the bridge:
/// - Effective capabilities are strictly clamped to `bridge_caps.clamp_for_role(bridge_role)`.
/// - When `effective_caps.has_full_control()` and `bridge_role == ClientRole::Controller`:
///   all requests pass through verbatim (including `AUTOMATIC_INPUT`).
/// - Otherwise:
///   - `Request::Hello` is upgraded to `Request::HelloPeer` carrying the
///     confined `bridge_role` and `effective_caps`.
///   - `Request::HelloPeer` has its `role` confined to `bridge_role` and its
///     `capabilities` intersected with `effective_caps` (fail-closed; never escalates).
///   - `Request::SetRole { role: Controller }` is allowed ONLY when
///     `effective_caps.can_fit_to_phone_resize()`; otherwise rejected locally.
///   - `Request::Resize` is allowed ONLY when `effective_caps.can_fit_to_phone_resize()`;
///     otherwise rejected locally (`herdr-core#69`).
///   - `Request::Write` is allowed ONLY when `effective_caps.can_write_input()`;
///     otherwise rejected locally.
///   - `Spawn`, `Kill`, `StopAll`, `SetAgentMeta`, `Hold`, `Limit`, `Stall` are
///     rejected locally whenever `!effective_caps.has_full_control()`.
pub fn confine_request(
    bridge_role: ClientRole,
    bridge_caps: CapabilityFlags,
    envelope: Envelope,
) -> ConfinementDecision {
    let effective = bridge_caps.clamp_for_role(bridge_role);
    if bridge_role == ClientRole::Controller && effective.has_full_control() {
        return ConfinementDecision::Forward(envelope);
    }
    let id = envelope.id;
    match envelope.request {
        Request::Hello { protocol, build } => ConfinementDecision::Forward(Envelope {
            id,
            request: Request::HelloPeer {
                protocol,
                min_protocol: None,
                max_protocol: None,
                build,
                role: bridge_role,
                capabilities: Some(effective),
            },
        }),
        Request::HelloPeer {
            protocol,
            min_protocol,
            max_protocol,
            build,
            role: _,
            capabilities,
        } => {
            let requested = capabilities.unwrap_or_else(|| CapabilityFlags::for_role(bridge_role));
            let confined_caps = requested
                .intersection(effective)
                .clamp_for_role(bridge_role);
            ConfinementDecision::Forward(Envelope {
                id,
                request: Request::HelloPeer {
                    protocol,
                    min_protocol,
                    max_protocol,
                    build,
                    role: bridge_role,
                    capabilities: Some(confined_caps),
                },
            })
        }
        Request::SetRole {
            role: ClientRole::Controller,
        } => {
            if effective.can_fit_to_phone_resize() {
                ConfinementDecision::Forward(Envelope {
                    id,
                    request: Request::SetRole {
                        role: ClientRole::Controller,
                    },
                })
            } else {
                ConfinementDecision::RejectLocally {
                    id,
                    error: "waylode-ptyd connect bridge is locked to observer role".into(),
                }
            }
        }
        Request::Resize { .. } => {
            if effective.can_fit_to_phone_resize() {
                ConfinementDecision::Forward(envelope)
            } else {
                ConfinementDecision::RejectLocally {
                    id,
                    error: "observer bridge may not resize PTY dimensions (herdr-core#69)".into(),
                }
            }
        }
        Request::Write { .. } => {
            if effective.can_write_input() {
                ConfinementDecision::Forward(envelope)
            } else {
                ConfinementDecision::RejectLocally {
                    id,
                    error: "observer bridge is read-only and may not write to a PTY".into(),
                }
            }
        }
        Request::Spawn { .. }
        | Request::Kill { .. }
        | Request::StopAll
        | Request::SetAgentMeta { .. }
        | Request::Hold { .. }
        | Request::Limit { .. }
        | Request::Stall { .. } => ConfinementDecision::RejectLocally {
            id,
            error: "bridge capabilities do not allow full_control lifecycle operations".into(),
        },
        other => ConfinementDecision::Forward(Envelope { id, request: other }),
    }
}

/// Verifies that the connected local `waylode-ptyd` socket belongs to the same
/// effective Unix UID (`getpeereid` on macOS/BSD, `SO_PEERCRED` on Linux).
pub fn verify_daemon_peer_uid(stream: &UnixStream) -> io::Result<()> {
    // SAFETY: `getuid()` reads the process's real user id and cannot fail.
    let own_uid = unsafe { libc::getuid() };
    match crate::local_socket::peer_uid(stream) {
        Some(uid) if uid == own_uid => Ok(()),
        Some(other) => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            format!(
                "refusing to bridge to waylode-ptyd socket owned by uid {other} (expected {own_uid})"
            ),
        )),
        None => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "cannot verify peer UID of local waylode-ptyd socket; failing closed",
        )),
    }
}

/// Connects to the local `waylode-ptyd` socket in `config.dir`, verifies
/// same-UID ownership, and bridges stdin/stdout cleanly until EOF.
pub fn run_connect(config: &ConnectConfig) -> i32 {
    let socket_path = config.dir.join(super::socket_name(PROTOCOL));
    let stream = match UnixStream::connect(&socket_path) {
        Ok(s) => s,
        Err(err) => {
            eprintln!(
                "waylode-ptyd connect: failed to connect to {}: {err}",
                socket_path.display()
            );
            return 1;
        }
    };
    if let Err(err) = verify_daemon_peer_uid(&stream) {
        eprintln!("waylode-ptyd connect: {err}");
        return 1;
    }
    match bridge_fd_to_unix_stream(
        libc::STDIN_FILENO,
        io::stdout(),
        stream,
        config.role,
        config.capabilities,
        config.format,
    ) {
        Ok(()) => 0,
        Err(err) => {
            eprintln!("waylode-ptyd connect: bridge error: {err}");
            1
        }
    }
}

/// Multiplexed non-blocking stdio-fd <-> `UnixStream` bridge driven by `poll(2)`.
///
/// Unlike a two-thread blocking pump, daemon socket EOF / `POLLHUP` immediately
/// flushes remaining output and returns without blocking on `stdin_fd` reads.
pub fn bridge_fd_to_unix_stream<W: Write>(
    stdin_fd: RawFd,
    mut client_out: W,
    mut socket: UnixStream,
    bridge_role: ClientRole,
    bridge_caps: CapabilityFlags,
    requested_format: WireFormat,
) -> io::Result<()> {
    socket.set_nonblocking(true)?;
    let sock_fd = socket.as_raw_fd();

    let mut active_format: Option<WireFormat> = match requested_format {
        WireFormat::Auto => None,
        WireFormat::Framed => Some(WireFormat::Framed),
        WireFormat::Ndjson => Some(WireFormat::Ndjson),
    };
    let mut motd_skipped_lines = 0usize;
    let mut motd_skipped_bytes = 0usize;

    let mut in_buf: Vec<u8> = Vec::with_capacity(8192);
    let mut sock_in_buf: Vec<u8> = Vec::with_capacity(8192);
    let mut sock_out_buf: Vec<u8> = Vec::with_capacity(8192);

    let mut stdin_eof = false;
    let mut shutdown_sent = false;
    let mut tmp = [0u8; 8192];

    let send_local_error =
        |out: &mut W, fmt: WireFormat, id: u64, error: String| -> io::Result<()> {
            let frame = HostFrame::Reply {
                id,
                ok: None,
                error: Some(error),
            };
            match fmt {
                WireFormat::Framed | WireFormat::Auto => proto::write_frame(out, &frame, b""),
                WireFormat::Ndjson => write_ndjson_host_frame(out, frame, b""),
            }
        };

    let enqueue_request = |env: Envelope,
                           payload: &[u8],
                           fmt: WireFormat,
                           sock_out: &mut Vec<u8>,
                           out: &mut W|
     -> io::Result<()> {
        match confine_request(bridge_role, bridge_caps, env) {
            ConfinementDecision::Forward(confined) => {
                let encoded = proto::encode_frame(&confined, payload)?;
                sock_out.extend_from_slice(&encoded);
                Ok(())
            }
            ConfinementDecision::RejectLocally { id, error } => {
                send_local_error(out, fmt, id, error)
            }
        }
    };

    let drain_daemon_frames = |sock_in: &mut Vec<u8>,
                               fmt: Option<WireFormat>,
                               out: &mut W|
     -> io::Result<()> {
        let mut wrote = false;
        loop {
            if sock_in.len() < 4 {
                break;
            }
            let hdr_len =
                u32::from_be_bytes([sock_in[0], sock_in[1], sock_in[2], sock_in[3]]) as usize;
            if hdr_len > MAX_HEADER_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("daemon frame header {hdr_len} exceeds limit {MAX_HEADER_BYTES}"),
                ));
            }
            if sock_in.len() < 4 + hdr_len + 4 {
                break;
            }
            let p_off = 4 + hdr_len;
            let payload_len = u32::from_be_bytes([
                sock_in[p_off],
                sock_in[p_off + 1],
                sock_in[p_off + 2],
                sock_in[p_off + 3],
            ]) as usize;
            if payload_len > MAX_PAYLOAD_BYTES {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    format!("daemon frame payload {payload_len} exceeds limit {MAX_PAYLOAD_BYTES}"),
                ));
            }
            let total = 8 + hdr_len + payload_len;
            if sock_in.len() < total {
                break;
            }
            match fmt.unwrap_or(WireFormat::Framed) {
                WireFormat::Framed | WireFormat::Auto => {
                    out.write_all(&sock_in[..total])?;
                }
                WireFormat::Ndjson => {
                    let frame = proto::decode::<HostFrame>(&sock_in[4..4 + hdr_len])?;
                    let payload = &sock_in[8 + hdr_len..total];
                    write_ndjson_host_frame(out, frame, payload)?;
                }
            }
            sock_in.drain(..total);
            wrote = true;
        }
        if wrote {
            out.flush()?;
        }
        Ok(())
    };

    loop {
        if stdin_eof && sock_out_buf.is_empty() && !shutdown_sent {
            let _ = socket.shutdown(Shutdown::Write);
            shutdown_sent = true;
        }

        let sock_events = if !sock_out_buf.is_empty() {
            libc::POLLIN | libc::POLLOUT
        } else {
            libc::POLLIN
        };

        let mut pfds = [
            libc::pollfd {
                fd: sock_fd,
                events: sock_events,
                revents: 0,
            },
            libc::pollfd {
                fd: stdin_fd,
                events: if stdin_eof { 0 } else { libc::POLLIN },
                revents: 0,
            },
        ];
        let nfds: libc::nfds_t = if stdin_eof { 1 } else { 2 };

        // SAFETY: `pfds` holds `nfds` valid file descriptors.
        let rc = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, -1) };
        if rc < 0 {
            let err = io::Error::last_os_error();
            if err.kind() == io::ErrorKind::Interrupted {
                continue;
            }
            return Err(err);
        }

        // 1. Daemon socket -> client stdout (always prioritized so daemon EOF tears down immediately).
        if (pfds[0].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            let mut daemon_eof = false;
            loop {
                match socket.read(&mut tmp) {
                    Ok(0) => {
                        daemon_eof = true;
                        break;
                    }
                    Ok(n) => sock_in_buf.extend_from_slice(&tmp[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                }
            }
            drain_daemon_frames(&mut sock_in_buf, active_format, &mut client_out)?;
            if daemon_eof || (pfds[0].revents & (libc::POLLHUP | libc::POLLERR)) != 0 {
                client_out.flush()?;
                return Ok(());
            }
        }

        // 2. Flush queued client frames -> daemon socket.
        if (pfds[0].revents & libc::POLLOUT) != 0 && !sock_out_buf.is_empty() {
            while !sock_out_buf.is_empty() {
                match socket.write(&sock_out_buf) {
                    Ok(0) => {
                        client_out.flush()?;
                        return Ok(());
                    }
                    Ok(n) => {
                        sock_out_buf.drain(..n);
                    }
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(e) if e.kind() == io::ErrorKind::BrokenPipe => {
                        client_out.flush()?;
                        return Ok(());
                    }
                    Err(e) => return Err(e),
                }
            }
        }

        // 3. Client stdin -> daemon socket (single poll-gated read so stdin never blocks).
        if !stdin_eof && (pfds[1].revents & (libc::POLLIN | libc::POLLHUP | libc::POLLERR)) != 0 {
            // SAFETY: `read` into `tmp` from `stdin_fd` after `poll` reported readiness.
            let n =
                unsafe { libc::read(stdin_fd, tmp.as_mut_ptr().cast::<libc::c_void>(), tmp.len()) };
            if n < 0 {
                let err = io::Error::last_os_error();
                if err.kind() == io::ErrorKind::Interrupted
                    || err.kind() == io::ErrorKind::WouldBlock
                {
                    continue;
                }
                return Err(err);
            }
            if n == 0 {
                stdin_eof = true;
                if active_format.is_none() && in_buf.is_empty() {
                    let _ = socket.shutdown(Shutdown::Both);
                    return Ok(());
                }
            } else {
                in_buf.extend_from_slice(&tmp[..n as usize]);
            }

            // Incrementally detect wire format (skipping leading MOTD lines) and parse frames.
            loop {
                if active_format.is_none() {
                    if in_buf.is_empty() {
                        break;
                    }
                    if in_buf[0] == 0x00 {
                        active_format = Some(WireFormat::Framed);
                    } else if let Some(nl_pos) = in_buf.iter().position(|&b| b == b'\n') {
                        let line_bytes: Vec<u8> = in_buf.drain(..=nl_pos).collect();
                        let trimmed = std::str::from_utf8(&line_bytes)
                            .map(str::trim)
                            .unwrap_or("");
                        if trimmed.starts_with('{') {
                            if let Ok((env, payload)) = parse_ndjson_request_line(trimmed) {
                                active_format = Some(WireFormat::Ndjson);
                                enqueue_request(
                                    env,
                                    &payload,
                                    WireFormat::Ndjson,
                                    &mut sock_out_buf,
                                    &mut client_out,
                                )?;
                                continue;
                            }
                        }
                        motd_skipped_lines = motd_skipped_lines.saturating_add(1);
                        motd_skipped_bytes = motd_skipped_bytes.saturating_add(line_bytes.len());
                        if motd_skipped_lines > MAX_MOTD_SKIP_LINES
                            || motd_skipped_bytes >= MAX_MOTD_SKIP_BYTES
                        {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!(
                                    "MOTD banner exceeded limit ({motd_skipped_lines} lines / {motd_skipped_bytes} bytes)"
                                ),
                            ));
                        }
                        continue;
                    } else {
                        break;
                    }
                }

                match active_format.unwrap() {
                    WireFormat::Framed | WireFormat::Auto => {
                        if in_buf.len() < 4 {
                            break;
                        }
                        let hdr_len =
                            u32::from_be_bytes([in_buf[0], in_buf[1], in_buf[2], in_buf[3]])
                                as usize;
                        if hdr_len > MAX_HEADER_BYTES {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!(
                                    "client frame header {hdr_len} exceeds limit {MAX_HEADER_BYTES}"
                                ),
                            ));
                        }
                        if in_buf.len() < 4 + hdr_len + 4 {
                            break;
                        }
                        let p_off = 4 + hdr_len;
                        let payload_len = u32::from_be_bytes([
                            in_buf[p_off],
                            in_buf[p_off + 1],
                            in_buf[p_off + 2],
                            in_buf[p_off + 3],
                        ]) as usize;
                        if payload_len > MAX_PAYLOAD_BYTES {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                format!(
                                    "client frame payload {payload_len} exceeds limit {MAX_PAYLOAD_BYTES}"
                                ),
                            ));
                        }
                        let total = 8 + hdr_len + payload_len;
                        if in_buf.len() < total {
                            break;
                        }
                        let env = proto::decode::<Envelope>(&in_buf[4..4 + hdr_len])?;
                        let payload = in_buf[8 + hdr_len..total].to_vec();
                        in_buf.drain(..total);
                        enqueue_request(
                            env,
                            &payload,
                            WireFormat::Framed,
                            &mut sock_out_buf,
                            &mut client_out,
                        )?;
                    }
                    WireFormat::Ndjson => {
                        let Some(nl_pos) = in_buf.iter().position(|&b| b == b'\n') else {
                            break;
                        };
                        let line_bytes: Vec<u8> = in_buf.drain(..=nl_pos).collect();
                        let line = std::str::from_utf8(&line_bytes).map_err(|e| {
                            io::Error::new(io::ErrorKind::InvalidData, format!("UTF-8 error: {e}"))
                        })?;
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let (env, payload) = parse_ndjson_request_line(trimmed)?;
                        enqueue_request(
                            env,
                            &payload,
                            WireFormat::Ndjson,
                            &mut sock_out_buf,
                            &mut client_out,
                        )?;
                    }
                }
            }
        }
    }
}

/// Bridges an arbitrary `BufRead` (stdin) + `Write` (stdout) to a connected
/// `UnixStream` speaking `waylode-ptyd` framed protocol, with clean EOF
/// half-close teardown.
pub fn bridge_stdio_to_unix_stream<R, W>(
    mut client_in: R,
    client_out: W,
    socket: UnixStream,
    bridge_role: ClientRole,
    bridge_caps: CapabilityFlags,
    requested_format: WireFormat,
) -> io::Result<()>
where
    R: BufRead + Send,
    W: Write + Send,
{
    let first = skip_motd_and_read_first(&mut client_in, requested_format)?;
    let (active_format, first_envelope, first_payload) = match first {
        DetectedFirstFrame::Eof => {
            let _ = socket.shutdown(Shutdown::Both);
            return Ok(());
        }
        DetectedFirstFrame::Framed {
            header, payload, ..
        } => {
            let env = proto::decode::<Envelope>(&header)?;
            (WireFormat::Framed, env, payload)
        }
        DetectedFirstFrame::Ndjson {
            envelope, payload, ..
        } => (WireFormat::Ndjson, envelope, payload),
    };

    let mut sock_writer = socket.try_clone()?;
    let sock_reader = socket;
    let out_lock = Arc::new(std::sync::Mutex::new(client_out));
    let out_for_reader = out_lock.clone();
    let stop_flag = Arc::new(AtomicBool::new(false));
    let stop_for_reader = stop_flag.clone();

    let send_local_error =
        |out_mutex: &std::sync::Mutex<W>, id: u64, error: String| -> io::Result<()> {
            let mut out = out_mutex
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let frame = HostFrame::Reply {
                id,
                ok: None,
                error: Some(error),
            };
            match active_format {
                WireFormat::Framed | WireFormat::Auto => proto::write_frame(&mut *out, &frame, b""),
                WireFormat::Ndjson => write_ndjson_host_frame(&mut *out, frame, b""),
            }
        };

    std::thread::scope(|scope| {
        // Pump 1: daemon Unix socket -> client stdout
        let reader_handle = scope.spawn(move || -> io::Result<()> {
            let mut reader = BufReader::new(sock_reader);
            loop {
                match proto::read_frame(&mut reader) {
                    Ok(Some((header, payload))) => {
                        let mut out = out_for_reader
                            .lock()
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                        match active_format {
                            WireFormat::Framed | WireFormat::Auto => {
                                // Forward raw framed bytes without re-serializing.
                                let mut raw = Vec::with_capacity(8 + header.len() + payload.len());
                                raw.extend_from_slice(&(header.len() as u32).to_be_bytes());
                                raw.extend_from_slice(&header);
                                raw.extend_from_slice(&(payload.len() as u32).to_be_bytes());
                                raw.extend_from_slice(&payload);
                                out.write_all(&raw)?;
                                out.flush()?;
                            }
                            WireFormat::Ndjson => {
                                let frame = proto::decode::<HostFrame>(&header)?;
                                write_ndjson_host_frame(&mut *out, frame, &payload)?;
                            }
                        }
                    }
                    Ok(None) => {
                        stop_for_reader.store(true, Ordering::Release);
                        break;
                    }
                    Err(err) => {
                        stop_for_reader.store(true, Ordering::Release);
                        return Err(err);
                    }
                }
            }
            Ok(())
        });

        // Pump 2: client stdin -> daemon Unix socket
        let write_result: io::Result<()> = (|| {
            // Handle the first already-decoded frame.
            match confine_request(bridge_role, bridge_caps, first_envelope) {
                ConfinementDecision::Forward(env) => {
                    proto::write_frame(&mut sock_writer, &env, &first_payload)?;
                }
                ConfinementDecision::RejectLocally { id, error } => {
                    send_local_error(&out_lock, id, error)?;
                }
            }

            match active_format {
                WireFormat::Framed | WireFormat::Auto => {
                    while !stop_flag.load(Ordering::Acquire) {
                        match proto::read_frame(&mut client_in)? {
                            Some((header, payload)) => {
                                let env = proto::decode::<Envelope>(&header)?;
                                match confine_request(bridge_role, bridge_caps, env) {
                                    ConfinementDecision::Forward(confined) => {
                                        proto::write_frame(&mut sock_writer, &confined, &payload)?;
                                    }
                                    ConfinementDecision::RejectLocally { id, error } => {
                                        send_local_error(&out_lock, id, error)?;
                                    }
                                }
                            }
                            None => break,
                        }
                    }
                }
                WireFormat::Ndjson => {
                    let mut line = String::new();
                    while !stop_flag.load(Ordering::Acquire) {
                        line.clear();
                        let n = client_in.read_line(&mut line)?;
                        if n == 0 {
                            break;
                        }
                        let trimmed = line.trim();
                        if trimmed.is_empty() {
                            continue;
                        }
                        let (env, payload) = parse_ndjson_request_line(trimmed)?;
                        match confine_request(bridge_role, bridge_caps, env) {
                            ConfinementDecision::Forward(confined) => {
                                proto::write_frame(&mut sock_writer, &confined, &payload)?;
                            }
                            ConfinementDecision::RejectLocally { id, error } => {
                                send_local_error(&out_lock, id, error)?;
                            }
                        }
                    }
                }
            }

            // Clean EOF teardown: half-close socket write side so the daemon
            // finishes sending any queued replies before closing its end.
            let _ = sock_writer.shutdown(Shutdown::Write);
            Ok(())
        })();

        let read_result = reader_handle
            .join()
            .unwrap_or_else(|_| Err(io::Error::other("socket reader thread panicked")));

        write_result?;
        read_result
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::terminal::host::proto::{Hello, AUTOMATIC_INPUT};
    use base64::Engine as _;
    use std::io::Cursor;

    #[test]
    fn skips_motd_banner_before_ndjson_handshake() {
        let mut wire = Vec::new();
        wire.extend_from_slice(b"Welcome to Ubuntu 24.04.1 LTS (GNU/Linux 6.8 x86_64)\n");
        wire.extend_from_slice(b"Last login: Thu Nov 26 05:00:00 2026 from 10.0.0.1\n\n");
        wire.extend_from_slice(
            br#"{"id":1,"op":"hello_peer","protocol":4,"build":"0.2.0","role":"observer"}"#,
        );
        wire.push(b'\n');

        let mut reader = BufReader::new(Cursor::new(wire));
        let detected = skip_motd_and_read_first(&mut reader, WireFormat::Auto).unwrap();
        assert_eq!(
            detected,
            DetectedFirstFrame::Ndjson {
                envelope: Envelope {
                    id: 1,
                    request: Request::HelloPeer {
                        protocol: 4,
                        min_protocol: None,
                        max_protocol: None,
                        build: "0.2.0".into(),
                        role: ClientRole::Observer,
                        capabilities: None,
                    },
                },
                payload: Vec::new(),
                motd_lines_skipped: 3,
            }
        );
    }

    #[test]
    fn skips_motd_banner_before_length_prefixed_framed_stream() {
        let mut wire = Vec::new();
        wire.extend_from_slice(b"Authorized uses only. All activity may be monitored.\n");
        let env = Envelope {
            id: 7,
            request: Request::Write {
                session: "term-1".into(),
                flags: AUTOMATIC_INPUT,
            },
        };
        proto::write_frame(&mut wire, &env, b"echo hi\n").unwrap();

        let mut reader = BufReader::new(Cursor::new(wire));
        let detected = skip_motd_and_read_first(&mut reader, WireFormat::Auto).unwrap();
        match detected {
            DetectedFirstFrame::Framed {
                header,
                payload,
                motd_lines_skipped,
            } => {
                assert_eq!(motd_lines_skipped, 1);
                assert_eq!(proto::decode::<Envelope>(&header).unwrap(), env);
                assert_eq!(payload, b"echo hi\n");
            }
            other => panic!("expected Framed, got {other:?}"),
        }
    }

    #[test]
    fn rejects_excessive_motd_banner_spam() {
        let spam = "MOTD noise line\n".repeat(MAX_MOTD_SKIP_LINES + 5);
        let mut reader = BufReader::new(Cursor::new(spam.into_bytes()));
        let err = skip_motd_and_read_first(&mut reader, WireFormat::Auto).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        assert!(err.to_string().contains("MOTD banner exceeded limit"));
    }

    #[test]
    fn observer_confinement_downgrades_hello_and_blocks_resize_write_and_escalation() {
        let hello = Envelope {
            id: 1,
            request: Request::Hello {
                protocol: PROTOCOL,
                build: "1.0.0".into(),
            },
        };
        assert_eq!(
            confine_request(ClientRole::Observer, CapabilityFlags::READ_ONLY, hello),
            ConfinementDecision::Forward(Envelope {
                id: 1,
                request: Request::HelloPeer {
                    protocol: PROTOCOL,
                    min_protocol: None,
                    max_protocol: None,
                    build: "1.0.0".into(),
                    role: ClientRole::Observer,
                    capabilities: Some(CapabilityFlags::READ_ONLY),
                },
            })
        );

        let escalate = Envelope {
            id: 2,
            request: Request::SetRole {
                role: ClientRole::Controller,
            },
        };
        assert!(matches!(
            confine_request(
                ClientRole::Observer,
                CapabilityFlags::READ_ONLY,
                escalate.clone()
            ),
            ConfinementDecision::RejectLocally { id: 2, .. }
        ));

        let resize = Envelope {
            id: 3,
            request: Request::Resize {
                session: "s1".into(),
                rows: 24,
                cols: 80,
            },
        };
        assert!(matches!(
            confine_request(
                ClientRole::Observer,
                CapabilityFlags::READ_ONLY,
                resize.clone()
            ),
            ConfinementDecision::RejectLocally { id: 3, .. }
        ));

        let write_req = Envelope {
            id: 4,
            request: Request::Write {
                session: "s1".into(),
                flags: AUTOMATIC_INPUT,
            },
        };
        assert!(matches!(
            confine_request(
                ClientRole::Observer,
                CapabilityFlags::READ_ONLY,
                write_req.clone()
            ),
            ConfinementDecision::RejectLocally { id: 4, .. }
        ));

        // Mobile interactive capabilities allow Write, SetRole(Controller), and Resize,
        // while still rejecting Kill and clamping full_control out of HelloPeer.
        assert_eq!(
            confine_request(
                ClientRole::Observer,
                CapabilityFlags::MOBILE_INTERACTIVE,
                write_req.clone()
            ),
            ConfinementDecision::Forward(write_req.clone())
        );
        assert_eq!(
            confine_request(
                ClientRole::Observer,
                CapabilityFlags::MOBILE_INTERACTIVE,
                escalate
            ),
            ConfinementDecision::Forward(Envelope {
                id: 2,
                request: Request::SetRole {
                    role: ClientRole::Controller,
                },
            })
        );
        assert_eq!(
            confine_request(
                ClientRole::Observer,
                CapabilityFlags::MOBILE_INTERACTIVE,
                resize.clone()
            ),
            ConfinementDecision::Forward(resize)
        );
        assert!(matches!(
            confine_request(
                ClientRole::Observer,
                CapabilityFlags::MOBILE_INTERACTIVE,
                Envelope {
                    id: 5,
                    request: Request::Kill {
                        session: "s1".into(),
                    },
                }
            ),
            ConfinementDecision::RejectLocally { id: 5, .. }
        ));

        // Controller role preserves AUTOMATIC_INPUT verbatim.
        assert_eq!(
            confine_request(
                ClientRole::Controller,
                CapabilityFlags::CONTROLLER_ALL,
                write_req.clone()
            ),
            ConfinementDecision::Forward(write_req)
        );
    }

    #[test]
    fn bridge_round_trips_ndjson_with_motd_and_automatic_input_and_clean_eof() {
        let (client_sock, mut daemon_sock) = UnixStream::pair().unwrap();
        verify_daemon_peer_uid(&client_sock).expect("same-UID socket pair verifies");

        // Spawn mock daemon speaking native length-prefixed frames.
        let daemon = std::thread::spawn(move || {
            let mut reader = BufReader::new(daemon_sock.try_clone().unwrap());
            let mut seen = Vec::new();
            while let Some((hdr, payload)) = proto::read_frame(&mut reader).unwrap() {
                let env = proto::decode::<Envelope>(&hdr).unwrap();
                let reply = match &env.request {
                    Request::HelloPeer { .. } => HostFrame::Reply {
                        id: env.id,
                        ok: Some(
                            serde_json::to_value(Hello {
                                protocol: PROTOCOL,
                                build: "0.2.0".into(),
                                pid: 42,
                                sessions: 1,
                                negotiated_protocol: Some(PROTOCOL),
                                granted_capabilities: Some(CapabilityFlags::CONTROLLER_ALL),
                            })
                            .unwrap(),
                        ),
                        error: None,
                    },
                    Request::Write { session, flags } => {
                        assert_eq!(session, "term-7");
                        assert_eq!(*flags, AUTOMATIC_INPUT);
                        assert_eq!(payload, b"cargo test\n");
                        HostFrame::Reply {
                            id: env.id,
                            ok: Some(serde_json::Value::Null),
                            error: None,
                        }
                    }
                    _ => HostFrame::Reply {
                        id: env.id,
                        ok: Some(serde_json::json!([])),
                        error: None,
                    },
                };
                seen.push((env, payload));
                proto::write_frame(&mut daemon_sock, &reply, b"").unwrap();
            }
            seen
        });

        let payload_b64 = base64::engine::general_purpose::STANDARD.encode(b"cargo test\n");
        let input = format!(
            "Welcome to remote devbox!\n\
             {{\"id\":1,\"op\":\"hello_peer\",\"protocol\":{PROTOCOL},\"build\":\"0.2.0\",\"role\":\"controller\"}}\n\
             {{\"id\":2,\"op\":\"write\",\"session\":\"term-7\",\"flags\":{AUTOMATIC_INPUT},\"payload_b64\":\"{payload_b64}\"}}\n"
        );
        let mut output = Vec::new();

        bridge_stdio_to_unix_stream(
            BufReader::new(Cursor::new(input.into_bytes())),
            &mut output,
            client_sock,
            ClientRole::Controller,
            CapabilityFlags::CONTROLLER_ALL,
            WireFormat::Auto,
        )
        .expect("bridge exits cleanly on EOF");

        let seen = daemon.join().unwrap();
        assert_eq!(seen.len(), 2);

        let lines: Vec<&str> = std::str::from_utf8(&output).unwrap().lines().collect();
        assert_eq!(lines.len(), 2);
        let f1: NdjsonHostFrame = serde_json::from_str(lines[0]).unwrap();
        assert!(matches!(
            f1.frame,
            HostFrame::Reply {
                id: 1,
                ok: Some(_),
                error: None
            }
        ));
        let f2: NdjsonHostFrame = serde_json::from_str(lines[1]).unwrap();
        assert!(matches!(
            f2.frame,
            HostFrame::Reply {
                id: 2,
                error: None,
                ..
            }
        ));
    }

    #[test]
    fn bridge_round_trips_binary_framed_stream_and_enforces_observer_role() {
        let (client_sock, mut daemon_sock) = UnixStream::pair().unwrap();

        let daemon = std::thread::spawn(move || {
            let mut reader = BufReader::new(daemon_sock.try_clone().unwrap());
            let mut received_ops = Vec::new();
            while let Some((hdr, _payload)) = proto::read_frame(&mut reader).unwrap() {
                let env = proto::decode::<Envelope>(&hdr).unwrap();
                received_ops.push(env.request.clone());
                let reply = HostFrame::Reply {
                    id: env.id,
                    ok: Some(serde_json::json!({"ok": true})),
                    error: None,
                };
                proto::write_frame(&mut daemon_sock, &reply, b"").unwrap();
            }
            received_ops
        });

        let mut client_in = Vec::new();
        // Legacy Hello must be confined to HelloPeer(Observer).
        proto::write_frame(
            &mut client_in,
            &Envelope {
                id: 1,
                request: Request::Hello {
                    protocol: PROTOCOL,
                    build: "0.2.0".into(),
                },
            },
            b"",
        )
        .unwrap();
        // Resize must be rejected locally without reaching the daemon.
        proto::write_frame(
            &mut client_in,
            &Envelope {
                id: 2,
                request: Request::Resize {
                    session: "term-1".into(),
                    rows: 20,
                    cols: 60,
                },
            },
            b"",
        )
        .unwrap();
        // List is read-only and must pass through.
        proto::write_frame(
            &mut client_in,
            &Envelope {
                id: 3,
                request: Request::List,
            },
            b"",
        )
        .unwrap();

        let mut client_out = Vec::new();
        bridge_stdio_to_unix_stream(
            BufReader::new(Cursor::new(client_in)),
            &mut client_out,
            client_sock,
            ClientRole::Observer,
            CapabilityFlags::READ_ONLY,
            WireFormat::Framed,
        )
        .unwrap();

        let received_ops = daemon.join().unwrap();
        assert_eq!(received_ops.len(), 2, "resize must never reach daemon");
        assert_eq!(
            received_ops[0],
            Request::HelloPeer {
                protocol: PROTOCOL,
                min_protocol: None,
                max_protocol: None,
                build: "0.2.0".into(),
                role: ClientRole::Observer,
                capabilities: Some(CapabilityFlags::READ_ONLY),
            }
        );
        assert_eq!(received_ops[1], Request::List);

        let mut out_cursor = Cursor::new(client_out);
        let mut replies = Vec::new();
        while let Some((hdr, _)) = proto::read_frame(&mut out_cursor).unwrap() {
            replies.push(proto::decode::<HostFrame>(&hdr).unwrap());
        }
        assert_eq!(replies.len(), 3);
        let resize_reply = replies
            .iter()
            .find(|f| matches!(f, HostFrame::Reply { id: 2, .. }))
            .unwrap();
        assert!(matches!(
            resize_reply,
            HostFrame::Reply { id: 2, ok: None, error: Some(msg) } if msg.contains("herdr-core#69")
        ));
    }

    #[test]
    fn multiplexed_bridge_exits_promptly_on_daemon_eof_even_when_stdin_stays_open() {
        let (client_sock, mut daemon_sock) = UnixStream::pair().unwrap();
        let (stdin_read, mut stdin_write) = UnixStream::pair().unwrap();

        // Daemon reads one List request, sends a reply, then immediately exits (closes socket).
        let daemon = std::thread::spawn(move || {
            let mut reader = BufReader::new(daemon_sock.try_clone().unwrap());
            let (hdr, _) = proto::read_frame(&mut reader).unwrap().unwrap();
            let env = proto::decode::<Envelope>(&hdr).unwrap();
            let reply = HostFrame::Reply {
                id: env.id,
                ok: Some(serde_json::json!([])),
                error: None,
            };
            proto::write_frame(&mut daemon_sock, &reply, b"").unwrap();
            drop(daemon_sock);
        });

        // Write one request on stdin_write, then intentionally keep stdin_write OPEN (no EOF).
        proto::write_frame(
            &mut stdin_write,
            &Envelope {
                id: 1,
                request: Request::List,
            },
            b"",
        )
        .unwrap();

        let start = std::time::Instant::now();
        let mut client_out = Vec::new();
        bridge_fd_to_unix_stream(
            stdin_read.as_raw_fd(),
            &mut client_out,
            client_sock,
            ClientRole::Controller,
            CapabilityFlags::CONTROLLER_ALL,
            WireFormat::Framed,
        )
        .expect("bridge should exit cleanly on daemon EOF");
        let elapsed = start.elapsed();

        // Keep stdin_write alive until after bridge_fd_to_unix_stream has returned.
        drop(stdin_write);
        daemon.join().unwrap();

        assert!(
            elapsed < std::time::Duration::from_millis(500),
            "bridge took {elapsed:?} to exit after daemon EOF with open stdin"
        );
        let mut out_cursor = Cursor::new(client_out);
        let (hdr, _) = proto::read_frame(&mut out_cursor).unwrap().unwrap();
        let frame = proto::decode::<HostFrame>(&hdr).unwrap();
        assert!(matches!(
            frame,
            HostFrame::Reply {
                id: 1,
                ok: Some(_),
                error: None
            }
        ));
    }
}
