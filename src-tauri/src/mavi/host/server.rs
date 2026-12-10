//! `waylode-mavid` Unix-socket server.
//!
//! Owns [`MaviEngine`] in a dedicated process separate from both the Waylode
//! desktop app and `waylode-ptyd`. Serves one connected app at a time over a
//! mode-`0600` private Unix socket guarded by `daemon_lock`. When the app
//! detaches, quits, or crashes, all live Mavi sessions keep executing and
//! buffering into their 24 MiB replay rings until the next app connects.

use super::proto::{self, Envelope, Hello, HostFrame, Request, Retired, PROTOCOL};
use crate::mavi::engine::MaviEngine;
use crate::mavi::session;
use serde::Serialize;
use std::io::BufReader;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long a write to the app may block before the app is treated as wedged
/// and disconnected (detaching it without stopping any Mavi session).
pub const WRITE_DEADLINE: Duration = Duration::from_secs(5);
/// How long a new connection has to send its opening `hello` or `retire`.
const HELLO_DEADLINE: Duration = Duration::from_secs(5);
/// Grace for a departing connection's EOF/cleanup to settle before rejecting a
/// successor's `hello`.
const DEPARTING_SETTLE: Duration = Duration::from_secs(2);
const HANDOFF_GRACE: Duration = Duration::from_millis(250);
/// Default idle timeout when no app is connected and zero live sessions remain.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(30);
/// Upper bound between idle checks while sessions are still running.
const ACTIVE_LOOK: Duration = Duration::from_secs(2);

/// Error text returned when a late `hello` races a granted `retire`.
pub(super) const RETIRING: &str = "This Mavi host is retiring.";

/// Exit codes returned by [`serve`].
pub mod exit_code {
    pub const IDLE: i32 = 0;
    pub const FAILED: i32 = 1;
    pub const OCCUPIED: i32 = 3;
}

/// Configuration for [`serve`].
#[derive(Debug, Clone)]
pub struct ServeConfig {
    /// Host directory holding `mavid-v<PROTOCOL>.sock`, its lock, and log.
    pub dir: PathBuf,
    /// Exit after this duration with no connected app and zero live sessions.
    pub idle_exit: Duration,
}

fn accept_wait(idle_for: Option<Duration>, idle_exit: Duration) -> Duration {
    match idle_for {
        Some(idle_for) => idle_exit.saturating_sub(idle_for),
        None => ACTIVE_LOOK.min(idle_exit / 2),
    }
    .max(Duration::from_millis(10))
}

#[derive(Default)]
struct IdleClock {
    since: Option<Instant>,
    visits_seen: u64,
}

impl IdleClock {
    fn look(&mut self, visits: u64, idle: bool, now: Instant) -> Option<Duration> {
        if visits != self.visits_seen {
            self.visits_seen = visits;
            self.since = None;
        }
        self.since = match (idle, self.since) {
            (false, _) => None,
            (true, None) => Some(now),
            (true, since) => since,
        };
        self.since.map(|since| now.saturating_duration_since(since))
    }
}

struct Conn {
    writer: Mutex<UnixStream>,
    control: UnixStream,
    closed: AtomicBool,
}

impl Conn {
    fn new(stream: &UnixStream) -> std::io::Result<Self> {
        Ok(Self {
            writer: Mutex::new(stream.try_clone()?),
            control: stream.try_clone()?,
            closed: AtomicBool::new(false),
        })
    }

    fn send(&self, header: &HostFrame) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("the app's connection is closed".into());
        }
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        proto::write_frame(&mut *writer, header, &[]).map_err(|error| {
            drop(writer);
            self.close();
            format!("the app's connection failed: {error}")
        })
    }

    fn reply(&self, id: u64, result: Result<serde_json::Value, String>) {
        let frame = match result {
            Ok(ok) => HostFrame::Reply {
                id,
                ok: Some(ok),
                error: None,
            },
            Err(error) => HostFrame::Reply {
                id,
                ok: None,
                error: Some(error),
            },
        };
        if let Err(error) = self.send(&frame) {
            log::debug!(target: "mavi_host", "a reply was not delivered: {error}");
        }
    }

    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let _ = self.control.shutdown(std::net::Shutdown::Both);
        }
    }

    fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct LinkState {
    current: Option<Arc<Conn>>,
    disconnecting: bool,
    introducing: usize,
}

#[derive(Default)]
struct Link {
    state: Mutex<LinkState>,
    changed: Condvar,
    visits: AtomicU64,
}

impl Link {
    fn current(&self) -> Option<Arc<Conn>> {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .current
            .clone()
    }

    fn is_idle(&self) -> bool {
        let state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        state.current.is_none() && !state.disconnecting && state.introducing == 0
    }

    fn send(&self, frame: &HostFrame) -> Result<(), String> {
        self.current()
            .ok_or_else(|| "no Waylode app is connected".to_string())?
            .send(frame)
    }

    fn wait_for_departing(&self) -> std::sync::MutexGuard<'_, LinkState> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let grace_deadline = Instant::now() + HANDOFF_GRACE;
        while !state.disconnecting {
            let Some(prev) = state.current.as_ref() else {
                return state;
            };
            if prev.is_closed() || crate::local_socket::peer_hung_up_silently(&prev.control) {
                prev.close();
                break;
            }
            let left = grace_deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return state;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        let settle_deadline = Instant::now() + DEPARTING_SETTLE;
        while state.disconnecting || state.current.as_ref().is_some_and(|c| c.is_closed()) {
            let left = settle_deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            state = self
                .changed
                .wait_timeout(state, left)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        state
    }
}

struct Host {
    engine: MaviEngine,
    link: Arc<Link>,
    retire: AtomicBool,
    wake: crate::local_socket::Wake,
}

struct Introducing(Arc<Host>);

impl Introducing {
    fn begin(host: &Arc<Host>) -> Self {
        host.link
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .introducing += 1;
        Self(Arc::clone(host))
    }
}

impl Drop for Introducing {
    fn drop(&mut self) {
        {
            let mut state = self
                .0
                .link
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            state.introducing -= 1;
            self.0.link.changed.notify_all();
        }
        self.0.wake.notify();
    }
}

fn json<T: Serialize>(value: T) -> Result<serde_json::Value, String> {
    serde_json::to_value(value).map_err(|error| error.to_string())
}

fn host_emit(link: Arc<Link>) -> session::Emit {
    Arc::new(move |name, mut payload| {
        if name == session::STATUS_EVENT {
            if let Some(obj) = payload.as_object_mut() {
                obj.insert("hosted".to_owned(), serde_json::Value::Bool(true));
            }
        }
        let _ = link.send(&HostFrame::Event {
            name: name.to_owned(),
            payload,
        });
    })
}

fn prepare(stream: &UnixStream) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(WRITE_DEADLINE))?;
    Ok(())
}

fn introduce(host: &Arc<Host>, conn: &Arc<Conn>, reader: &mut BufReader<UnixStream>) -> bool {
    let _ = reader.get_ref().set_read_timeout(Some(HELLO_DEADLINE));
    let first = proto::read_frame(reader)
        .ok()
        .flatten()
        .and_then(|(header, _)| proto::decode::<Envelope>(&header).ok());
    let _ = reader.get_ref().set_read_timeout(None);
    let Some(Envelope { id, request }) = first else {
        return false;
    };
    match request {
        Request::Hello { protocol, build } => {
            let mut state = host.link.wait_for_departing();
            if host.retire.load(Ordering::Acquire) {
                drop(state);
                conn.reply(id, Err(RETIRING.into()));
                return false;
            }
            if state.disconnecting || state.current.is_some() {
                drop(state);
                conn.reply(
                    id,
                    Err("Another Waylode window is connected to this Mavi host.".into()),
                );
                return false;
            }
            conn.reply(
                id,
                json(Hello {
                    protocol: PROTOCOL,
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                    pid: std::process::id(),
                    sessions: host.engine.live_count(),
                }),
            );
            if protocol != PROTOCOL {
                log::warn!(
                    target: "mavi_host",
                    "an app speaking protocol {protocol} (build {build}) was turned away; this host speaks {PROTOCOL}"
                );
                return false;
            }
            if build != crate::updates::CURRENT_VERSION {
                log::info!(
                    target: "mavi_host",
                    "app build {build} connected to host build {}",
                    crate::updates::CURRENT_VERSION
                );
            }
            state.current = Some(Arc::clone(conn));
            host.link.visits.fetch_add(1, Ordering::Release);
            host.link.changed.notify_all();
            drop(state);
            true
        }
        Request::Retire => {
            let state = host.link.wait_for_departing();
            let sessions = host.engine.live_count();
            let connected = state.disconnecting || state.current.is_some();
            let retired = sessions == 0 && !connected;
            if retired {
                host.retire.store(true, Ordering::Release);
            }
            drop(state);
            if retired {
                host.wake.notify();
            }
            conn.reply(id, json(Retired { retired, sessions }));
            false
        }
        _ => {
            conn.reply(id, Err("the first request must be hello".into()));
            false
        }
    }
}

fn dispatch(host: &Arc<Host>, request: Request) -> Result<serde_json::Value, String> {
    match request {
        Request::Hello { .. } => Err("hello is only sent once per connection".into()),
        Request::Retire => {
            let sessions = host.engine.live_count();
            json(Retired {
                retired: false,
                sessions,
            })
        }
        Request::Start { request } => {
            let emit = host_emit(Arc::clone(&host.link));
            let summary = host
                .engine
                .start(request, emit)
                .map_err(|e| e.message().to_owned())?;
            json(summary)
        }
        Request::Send {
            id,
            text,
            attachments,
        } => {
            let turn = host
                .engine
                .send_with_attachments(&id, &text, &attachments)
                .map_err(|e| e.message().to_owned())?;
            json(turn)
        }
        Request::Answer {
            id,
            request_id,
            decision,
            message,
        } => {
            host.engine
                .answer(&id, &request_id, &decision, message.as_deref())
                .map_err(|e| e.message().to_owned())?;
            json(())
        }
        Request::Interrupt { id } => {
            host.engine
                .interrupt(&id)
                .map_err(|e| e.message().to_owned())?;
            json(())
        }
        Request::SetMode {
            id,
            mode,
            acknowledged,
        } => {
            let summary = host
                .engine
                .set_mode(&id, &mode, acknowledged)
                .map_err(|e| e.message().to_owned())?;
            json(summary)
        }
        Request::Stop { id } => {
            host.engine.stop(&id).map_err(|e| e.message().to_owned())?;
            json(())
        }
        Request::StopAll => {
            host.engine.stop_all();
            json(())
        }
        Request::List => json(host.engine.list()),
        Request::Events { id, after } => {
            let replay = host
                .engine
                .events(&id, after)
                .map_err(|e| e.message().to_owned())?;
            json(replay)
        }
        Request::FileDiff { id, path } => {
            let diff = host
                .engine
                .file_diff(&id, &path)
                .map_err(|e| e.message().to_owned())?;
            json(diff)
        }
    }
}

fn serve_connection(host: Arc<Host>, stream: UnixStream, introducing: Introducing) {
    if let Err(error) = prepare(&stream) {
        log::warn!(target: "mavi_host", "a connection could not be prepared: {error}");
        return;
    }
    let conn = match Conn::new(&stream) {
        Ok(conn) => Arc::new(conn),
        Err(error) => {
            log::warn!(target: "mavi_host", "a connection could not be cloned: {error}");
            return;
        }
    };
    let mut reader = BufReader::new(stream);
    let accepted = introduce(&host, &conn, &mut reader);
    drop(introducing);
    if !accepted {
        conn.close();
        return;
    }
    loop {
        match proto::read_frame(&mut reader) {
            Ok(Some((header, _payload))) => match proto::decode::<Envelope>(&header) {
                Ok(Envelope { id, request }) => {
                    let host = Arc::clone(&host);
                    let reply_conn = Arc::clone(&conn);
                    let spawned = crate::supervisor::spawn_one_of_many(
                        "mavi-host-request",
                        "mavi host request",
                        move || {
                            let answer = dispatch(&host, request);
                            reply_conn.reply(id, answer);
                        },
                    );
                    if let Err(error) = spawned {
                        conn.reply(
                            id,
                            Err(format!("The Mavi host could not run that request: {error}")),
                        );
                    }
                }
                Err(error) => {
                    log::warn!(target: "mavi_host", "a malformed request ended the connection: {error}");
                    break;
                }
            },
            Ok(None) => break,
            Err(error) => {
                log::warn!(target: "mavi_host", "an unreadable request ended the connection: {error}");
                break;
            }
        }
    }
    // Detach the app cleanly without stopping any hosted Mavi sessions.
    conn.close();
    {
        let mut state = host
            .link
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        if state
            .current
            .as_ref()
            .is_some_and(|c| Arc::ptr_eq(c, &conn))
        {
            state.current = None;
            state.disconnecting = false;
            host.link.changed.notify_all();
        }
    }
    host.wake.notify();
}

/// Runs the Mavi host daemon until idle timeout, retirement, or signal.
pub fn serve(config: ServeConfig) -> i32 {
    serve_with(config, MaviEngine::new_hosted(), true)
}

#[cfg(test)]
pub(crate) fn serve_for_unit_test(config: ServeConfig, engine: MaviEngine) -> i32 {
    serve_with(config, engine, false)
}

fn serve_with(config: ServeConfig, engine: MaviEngine, install_shutdown_hook: bool) -> i32 {
    if let Err(error) = crate::local_socket::private_dir(&config.dir) {
        eprintln!("waylode-mavid: {error}");
        return exit_code::FAILED;
    }
    let _lock = match crate::daemon_lock::acquire_named(
        &config.dir,
        &super::lock_name(PROTOCOL),
        crate::updates::CURRENT_VERSION,
    ) {
        crate::daemon_lock::Acquire::Held(lock) => lock,
        crate::daemon_lock::Acquire::Occupied(owner) => {
            eprintln!(
                "waylode-mavid: another Mavi host (pid {:?}, build {:?}) already serves protocol {PROTOCOL} in {}",
                owner.pid,
                owner.version,
                config.dir.display()
            );
            return exit_code::OCCUPIED;
        }
        crate::daemon_lock::Acquire::Unavailable(error) => {
            eprintln!("waylode-mavid: {error}");
            return exit_code::FAILED;
        }
    };
    let socket = config.dir.join(super::socket_name(PROTOCOL));
    let listener = match crate::local_socket::bind_private(&socket, "mavi host socket") {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("waylode-mavid: {error}");
            return exit_code::FAILED;
        }
    };
    let wake = match crate::local_socket::Wake::new() {
        Ok(wake) => wake,
        Err(error) => {
            eprintln!("waylode-mavid: {error}");
            return exit_code::FAILED;
        }
    };
    let host = Arc::new(Host {
        engine,
        link: Arc::default(),
        retire: AtomicBool::new(false),
        wake,
    });
    if install_shutdown_hook {
        let host = Arc::clone(&host);
        crate::procguard::set_shutdown_hook(move || {
            log::info!(target: "mavi_host", "signalled: stopping every Mavi session");
            host.engine.stop_all();
        });
    }
    log::info!(
        target: "mavi_host",
        "mavi host (protocol {PROTOCOL}, build {}) listening",
        crate::updates::CURRENT_VERSION
    );
    // SAFETY: `getuid` reads this process's real user id and cannot fail.
    let own = unsafe { libc::getuid() };
    let mut clock = IdleClock {
        since: Some(Instant::now()),
        visits_seen: 0,
    };
    let code = loop {
        if host.retire.load(Ordering::Acquire) {
            log::info!(target: "mavi_host", "retired by a newer app");
            break exit_code::IDLE;
        }
        let idle = host.link.is_idle() && host.engine.live_count() == 0;
        let idle_for = clock.look(
            host.link.visits.load(Ordering::Acquire),
            idle,
            Instant::now(),
        );
        if idle_for.is_some_and(|idle_for| idle_for >= config.idle_exit) {
            log::info!(
                target: "mavi_host",
                "no app and no live Mavi sessions for {:?}; exiting",
                config.idle_exit
            );
            break exit_code::IDLE;
        }
        let wait = accept_wait(idle_for, config.idle_exit);
        let ready = crate::local_socket::wait_readable_or_woken_within(
            listener.as_raw_fd(),
            host.wake.reader_fd(),
            Some(wait),
        );
        if ready.woken {
            host.wake.drain();
        }
        if !ready.listener {
            continue;
        }
        match crate::procguard::with_inheritance_lock(|| listener.accept()) {
            Ok((stream, _)) => {
                if crate::local_socket::peer_uid(&stream) != Some(own) {
                    log::warn!(target: "mavi_host", "a connection from another user was refused");
                    continue;
                }
                let introducing = Introducing::begin(&host);
                let host = Arc::clone(&host);
                if let Err(error) = crate::supervisor::spawn_one_of_many(
                    "mavi-host-connection",
                    "mavi host connection",
                    move || serve_connection(host, stream, introducing),
                ) {
                    log::warn!(target: "mavi_host", "a connection could not be served: {error}");
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) => {}
            Err(error) => {
                log::error!(target: "mavi_host", "the Mavi host stopped accepting: {error}");
                break exit_code::FAILED;
            }
        }
    };
    drop(listener);
    let _ = std::fs::remove_file(&socket);
    code
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mavi::host::client::{HostClient, HostConfig};
    use crate::mavi::host::proto::{Envelope, HostFrame, Request, Retired, PROTOCOL};
    use std::os::unix::net::UnixStream;
    use std::sync::Arc;

    fn wait_for_socket(path: &PathBuf) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if path.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        panic!("socket {:?} did not appear in time", path);
    }

    #[test]
    fn server_single_client_detach_reconnect_and_idle_exit() {
        let dir = tempfile::tempdir().unwrap();
        let host_dir = dir.path().join("mavi-host");
        let sock = host_dir.join(super::super::socket_name(PROTOCOL));
        let cfg = ServerConfig {
            dir: host_dir.clone(),
            idle_exit: Duration::from_millis(250),
        };
        let handle = std::thread::spawn(move || serve_for_unit_test(cfg));
        wait_for_socket(&sock);

        let client1 = HostClient::new(
            HostConfig {
                dir: host_dir.clone(),
                binary: None,
                idle_exit: Some(Duration::from_millis(250)),
            },
            Arc::new(|_, _| {}),
        );
        assert!(client1.list().unwrap().is_empty());

        // A second concurrent connection must be refused by the single-client lock.
        let mut raw = UnixStream::connect(&sock).unwrap();
        let req = serde_json::to_vec(&Envelope {
            id: 1,
            request: Request::Hello {
                protocol: PROTOCOL,
                build: "test".into(),
            },
        })
        .unwrap();
        proto::write_frame(&mut raw, &req, &[]).unwrap();
        let (head, _) = proto::read_frame(&mut raw).unwrap().unwrap();
        match proto::decode::<HostFrame>(&head).unwrap() {
            HostFrame::Reply { error: Some(_), .. } => {}
            other => panic!("expected second client hello refusal, got {other:?}"),
        }
        drop(raw);

        // Detaching client1 leaves the host running so client2 can reconnect cleanly.
        client1.detach();
        let client2 = HostClient::new(
            HostConfig {
                dir: host_dir.clone(),
                binary: None,
                idle_exit: Some(Duration::from_millis(250)),
            },
            Arc::new(|_, _| {}),
        );
        assert!(client2.list().unwrap().is_empty());
        client2.detach();

        // With no client and no live sessions, the server exits cleanly and removes its socket.
        let code = handle.join().unwrap();
        assert_eq!(code, exit_code::IDLE);
        assert!(!sock.exists());
    }

    #[test]
    fn server_retires_when_idle() {
        let dir = tempfile::tempdir().unwrap();
        let host_dir = dir.path().join("mavi-host");
        let sock = host_dir.join(super::super::socket_name(PROTOCOL));
        let cfg = ServerConfig {
            dir: host_dir,
            idle_exit: Duration::from_secs(30),
        };
        let handle = std::thread::spawn(move || serve_for_unit_test(cfg));
        wait_for_socket(&sock);

        let mut raw = UnixStream::connect(&sock).unwrap();
        let req = serde_json::to_vec(&Envelope {
            id: 1,
            request: Request::Retire,
        })
        .unwrap();
        proto::write_frame(&mut raw, &req, &[]).unwrap();
        let (head, _) = proto::read_frame(&mut raw).unwrap().unwrap();
        match proto::decode::<HostFrame>(&head).unwrap() {
            HostFrame::Reply { ok: Some(val), .. } => {
                let retired: Retired = serde_json::from_value(val).unwrap();
                assert!(retired.retired);
                assert_eq!(retired.sessions, 0);
            }
            other => panic!("expected retired reply, got {other:?}"),
        }
        drop(raw);

        let code = handle.join().unwrap();
        assert_eq!(code, exit_code::IDLE);
        assert!(!sock.exists());
    }
}
