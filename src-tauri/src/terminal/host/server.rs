//! `gitpulse-ptyd`: the process that holds the terminals.
//!
//! It runs the same engine the app runs in-process — `start_session`, the
//! reader, `OutputFlow`, `kill_session` — and answers one connected app over a
//! private unix socket. Because the PTY masters live here, an app that quits,
//! crashes or is killed takes no session with it: the host detaches every view,
//! keeps reading into each session's ring, writes down every exit, and waits for
//! an app to come back.
//!
//! One app at a time. A second one is refused while the first is connected,
//! with a reason; when the first one's connection ends — it quit, crashed, or
//! stopped reading for [`WRITE_DEADLINE`] — the next is welcome.

use super::proto::{
    self, Envelope, Hello, HostFrame, Request, Retired, WireEnded, WireNotice, PROTOCOL,
};
use super::receipts::Receipts;
use super::transcripts::{ArmError, Limits, Transcripts};
use crate::terminal::{
    engine, Engine, OutputSink, Place, SessionEnded, SessionEvents, TerminalLossPayload,
    TranscriptRead,
};
use serde::Serialize;
use std::collections::HashMap;
use std::io::BufReader;
use std::os::unix::io::AsRawFd;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

/// How long a write to the app may block before the app is taken to be gone.
/// A live app reads on a thread of its own, so only a stopped or wedged one
/// takes this long; its connection is closed and every session is detached,
/// which is what its death would have done.
pub const WRITE_DEADLINE: Duration = Duration::from_secs(5);
/// How long a new connection has to introduce itself.
const HELLO_DEADLINE: Duration = Duration::from_secs(5);
/// How long `introduce` / `Retire` waits for a connection whose peer has
/// already hung up to finish its `disconnected` cleanup.
const DEPARTING_SETTLE: Duration = Duration::from_secs(2);
/// Brief grace when a second `Hello` arrives before EOF is visible (e.g. a
/// final fire-and-forget frame queued ahead of FIN). Wakes immediately via
/// `Condvar` when the departing connection ends.
const HANDOFF_GRACE: Duration = Duration::from_millis(250);
/// The default for how long a host with no app and no sessions waits before it
/// exits.
pub const DEFAULT_IDLE_EXIT: Duration = Duration::from_secs(30);
/// The default for how long a detached, provably idle plain shell survives
/// before `waylode-ptyd` reaps it.
pub const DEFAULT_DETACHED_SHELL_TTL: Duration = Duration::from_secs(15 * 60);
/// Minimum configurable detached shell TTL via CLI flags.
pub const MIN_DETACHED_SHELL_TTL: Duration = Duration::from_secs(1);
/// Maximum configurable detached shell TTL via CLI flags (24 hours).
pub const MAX_DETACHED_SHELL_TTL: Duration = Duration::from_secs(24 * 60 * 60);
/// Socket send buffer asked for: a few output messages, so a burst does not
/// make the reader wait on the app's read loop for each one.
const SEND_BUFFER_BYTES: libc::c_int = 1024 * 1024;

/// How `serve` was started.
#[derive(Debug, Clone)]
pub struct ServeConfig {
    /// The host directory: socket, lock and receipts.
    pub dir: PathBuf,
    pub idle_exit: Duration,
    /// How long a detached, provably idle plain shell may sit before being
    /// reaped.
    pub detached_shell_ttl: Duration,
    /// When set, counts every time the accept loop wakes, so a test can say
    /// what an idle host costs. The binary passes `None`.
    pub wakeups: Option<Arc<AtomicU64>>,
}

/// The longest a host with an app or sessions goes without looking at whether
/// it has become idle. An app leaving wakes the loop, but the last session
/// ending does not, so this is the most the idle clock can start late; a host
/// about to be idle anyway looks sooner (`accept_wait`).
const ACTIVE_LOOK: Duration = Duration::from_secs(2);
/// Upper bound on how long the host waits between detached idle-shell reaper
/// passes when at least one detached session exists.
const MAX_REAP_SWEEP: Duration = Duration::from_secs(30);
/// Lower bound on how frequently the reaper sweep runs.
const MIN_REAP_SWEEP: Duration = Duration::from_millis(50);

fn reap_sweep_interval(ttl: Duration) -> Duration {
    (ttl / 4).clamp(MIN_REAP_SWEEP, MAX_REAP_SWEEP)
}

/// How long the accept loop sleeps. An idle host sleeps until it is due to
/// exit, and wakes for nothing else but a connection, a granted retire, an
/// introduction ending (`Introducing`'s drop, a failed hello included) or an
/// app leaving (`disconnected`); one that is not idle looks again after
/// `ACTIVE_LOOK`, or half its idle limit if that is shorter, or sooner if a
/// detached-shell reaper sweep is due (`reap_in`).
fn accept_wait(
    idle_for: Option<Duration>,
    idle_exit: Duration,
    reap_in: Option<Duration>,
) -> Duration {
    let base = match idle_for {
        Some(idle_for) => idle_exit.saturating_sub(idle_for),
        None => ACTIVE_LOOK.min(idle_exit / 2),
    };
    let bounded = match reap_in {
        Some(reap_in) => base.min(reap_in),
        None => base,
    };
    bounded.max(Duration::from_millis(10))
}

/// How long the host has been idle, kept from lap to lap of the accept loop.
#[derive(Default)]
struct IdleClock {
    since: Option<Instant>,
    visits_seen: u64,
}

impl IdleClock {
    /// One look. `visits` is `Link::visits`: an app that has connected since
    /// the last look restarts the clock even if it has already left, because
    /// the clock counts from its departure, not from before it. Returns how
    /// long the host has been idle, or `None` while it is not.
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

/// Why `serve` ended, as the binary's exit code.
pub mod exit_code {
    pub const IDLE: i32 = 0;
    pub const FAILED: i32 = 1;
    pub const OCCUPIED: i32 = 3;
}

/// The one app connection.
struct Conn {
    writer: Mutex<UnixStream>,
    /// Kept to shut the connection down from any thread, which ends its read
    /// loop as well.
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

    fn send(&self, header: &HostFrame, payload: &[u8]) -> Result<(), String> {
        if self.closed.load(Ordering::Acquire) {
            return Err("the app's connection is closed".into());
        }
        let mut writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        proto::write_frame(&mut *writer, header, payload).map_err(|error| {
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
        if let Err(error) = self.send(&frame, &[]) {
            log::debug!(target: "terminal_host", "a reply was not delivered: {error}");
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
    /// True while a departing connection is running `detach_all` and releasing
    /// holds, so a successor never attaches views before the departing cleanup
    /// finishes.
    disconnecting: bool,
    /// Connections accepted whose first frame has not been dealt with. Each
    /// is an app that may be about to connect, so the host is not idle while
    /// any exist: a visit begins at the accept, not at the hello.
    introducing: usize,
}

/// Whichever app is connected now.
#[derive(Default)]
struct Link {
    state: Mutex<LinkState>,
    changed: Condvar,
    /// How many apps have connected. The accept loop compares it from lap to
    /// lap, so a visit that began and ended between two laps still restarts
    /// the idle clock.
    visits: AtomicU64,
}

/// A connection that has been accepted and has not yet been introduced. The
/// host counts it as an app on the way until this drops.
struct Introducing(Arc<Host>);

impl Introducing {
    fn begin(host: &Arc<Host>) -> Self {
        host.link
            .state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .introducing += 1;
        Self(host.clone())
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
        // The host may now be idle (a hello that failed), and its idle clock
        // starts from here, not from whenever the accept loop next looks.
        self.0.wake.notify();
    }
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

    fn send(&self, header: &HostFrame, payload: &[u8]) -> Result<(), String> {
        self.current()
            .ok_or_else(|| "no Waylode app is connected".to_string())?
            .send(header, payload)
    }

    /// Waits out a connection that is already disconnecting or whose peer has
    /// hung up (`local_socket::peer_hung_up_silently`), plus a brief
    /// `HANDOFF_GRACE` in case final bytes precede FIN.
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

/// Every session's output goes to whichever app is connected. With none, the
/// engine has detached every session and holds instead of sending, and its
/// reader answers the program's queries. The app answers them otherwise: its
/// views, as they did before the host existed, or the app itself for a
/// request no view there was shown (`HostClient`'s `output`).
fn link_sink(link: Arc<Link>, engine: Engine) -> OutputSink {
    OutputSink::from_fn(move |session, data| match data {
        Some(bytes) => {
            let written = crate::terminal::engine_session_written(&engine, session);
            link.send(
                &HostFrame::Output {
                    session: session.to_owned(),
                    written,
                },
                bytes,
            )
        }
        None => link.send(
            &HostFrame::End {
                session: session.to_owned(),
            },
            &[],
        ),
    })
    .relayed_to_views()
}

/// What a session stopped by the host's own signal hook ended with. The
/// system (a restart, a logout, `kill`) stopped the host, so the session
/// ended without the person asking: the ledger offers it to reopen.
pub(super) const HOST_SIGNALLED: &str =
    "The terminal host was stopped by the system (a restart, logout or kill) while this session ran.";

/// Puts [`HOST_SIGNALLED`] on an exit the signal hook caused. GitPulse ended
/// the session, but nobody chose to: without a reason the exit is
/// indistinguishable from a Close, which is never offered.
fn mark_signalled(payload: &mut crate::terminal::TerminalExitPayload, signalled: bool) {
    if signalled && payload.error.is_none() {
        payload.error = Some(HOST_SIGNALLED.to_owned());
    }
}

/// One session's events, as frames to the app, and its exit on disk first.
struct HostEvents {
    link: Arc<Link>,
    receipts: Arc<Receipts>,
    run_id: Option<String>,
    /// Set by the signal hook before it stops the sessions.
    signalled: Arc<AtomicBool>,
    /// Kill origins recorded by host-initiated closes (such as `IdleReaper`),
    /// consumed when the session's exit receipt is written.
    reaped_origins: Arc<Mutex<HashMap<String, crate::terminal::KillOrigin>>>,
}

impl SessionEvents for HostEvents {
    fn loss(&self, loss: TerminalLossPayload) {
        let _ = self.link.send(&HostFrame::Loss { loss }, &[]);
    }

    fn notice(&self, notice: crate::alerts::Notice) {
        let notice = WireNotice::from_notice(&notice);
        let _ = self.link.send(&HostFrame::Notice { notice }, &[]);
    }

    fn scan_drops(&self, dropped: u64) {
        let _ = self.link.send(&HostFrame::ScanDrops { dropped }, &[]);
    }

    fn exit(&self, ended: SessionEnded) {
        let mut payload = ended.payload;
        mark_signalled(&mut payload, self.signalled.load(Ordering::SeqCst));
        let kill_origin = self
            .reaped_origins
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&payload.id)
            .or(ended.kill_origin);
        let ended = WireEnded {
            payload,
            ended_by_gitpulse: ended.ended_by_gitpulse,
            program: ended.program,
            cwd: ended.cwd,
            run_id: self.run_id.clone(),
            kill_origin,
        };
        // On disk before anyone is told: an app that misses the frame (none
        // is connected, or it dies reading it) learns of it at its next start.
        if let Err(error) = self.receipts.exited(&ended) {
            log::error!(target: "terminal_host", "a session's exit could not be recorded: {error}");
        }
        if let Err(error) = self.link.send(&HostFrame::Exit { ended }, &[]) {
            log::info!(target: "terminal_host", "a session ended with no app to tell; its receipt is kept: {error}");
        }
    }
}

struct Host {
    engine: Engine,
    link: Arc<Link>,
    receipts: Arc<Receipts>,
    /// Each session's saved output, or why the store could not be opened: a
    /// host that cannot keep transcripts still holds terminals, and says so
    /// when asked rather than answering as if it had looked.
    transcripts: Result<Arc<Transcripts>, String>,
    /// Test-only master holds (`Request::Hold`), released by `Release` or
    /// when the connection that took them ends.
    holds: Mutex<HashMap<String, engine::MasterHold>>,
    /// Set by a granted `Retire`: the accept loop ends.
    retire: AtomicBool,
    /// Wakes the accept loop when `retire` is set, when an introduction ends
    /// and when an app leaves, which it would otherwise find only at its next
    /// look.
    wake: crate::local_socket::Wake,
    /// Set by the signal hook before it stops every session, so their exits
    /// say the system stopped them ([`HOST_SIGNALLED`]).
    signalled: Arc<AtomicBool>,
    /// Origins of host-initiated reaps (keyed by session id), read by
    /// `HostEvents::exit` when writing the durable exit receipt.
    reaped_origins: Arc<Mutex<HashMap<String, crate::terminal::KillOrigin>>>,
    /// Ensures at most one idle-shell reaper pass runs on the control pool at
    /// a time.
    reap_in_flight: AtomicBool,
}

impl Host {
    fn session_count(&self) -> usize {
        self.engine.lock_sessions().len()
    }

    fn sink(&self) -> OutputSink {
        link_sink(self.link.clone(), self.engine.clone())
    }

    fn control(&self, request: Request) -> Result<serde_json::Value, String> {
        match request {
            Request::Spawn { request } => {
                let session = request.session_id.clone();
                // Refused before a receipt is written: a duplicate must not
                // touch the live session's file.
                if self.engine.lock_sessions().contains_key(&session) {
                    return Err(format!("Terminal session '{session}' already exists"));
                }
                let program = request
                    .program
                    .clone()
                    .filter(|p| !p.trim().is_empty())
                    .unwrap_or_else(engine::default_shell);
                let place = match &request.place {
                    Place::Repo { repo_path, .. } => repo_path.clone(),
                    Place::Task { cwd } => cwd.clone(),
                };
                self.receipts
                    .spawned(&session, request.run_id.as_deref(), &program, &place)?;
                // Armed before the fork, so the ring of a program that prints
                // and exits at once is already copying its first byte.
                if let Ok(transcripts) = &self.transcripts {
                    match transcripts.arm(&session, request.run_id.as_deref()) {
                        Ok(tap) => self.engine.ring_taps.arm(&session, tap),
                        // Another request is starting this very id; the engine
                        // refuses the second, and must not touch the first's.
                        Err(ArmError::Duplicate) => {
                            return Err(format!("Terminal session '{session}' already exists"))
                        }
                        Err(ArmError::Closed) => {
                            log::warn!(target: "terminal_host", "a session starts without a transcript: the store has stopped")
                        }
                    }
                }
                let events = Arc::new(HostEvents {
                    link: self.link.clone(),
                    receipts: self.receipts.clone(),
                    run_id: request.run_id.clone(),
                    signalled: self.signalled.clone(),
                    reaped_origins: self.reaped_origins.clone(),
                });
                match engine::start_unobserved(&self.engine, request, self.sink(), events) {
                    Ok(started) => {
                        let (process, process_error) = match started.process {
                            Ok(process) => (Some(process), None),
                            Err(error) => (None, Some(error)),
                        };
                        json(proto::SpawnReply {
                            spawned: started.spawned,
                            process,
                            process_error,
                        })
                    }
                    Err(error) => {
                        // Only a session whose reader never started has no
                        // exit coming; one that started reports its own.
                        self.engine.ring_taps.disarm(&session);
                        if !self.engine.lock_sessions().contains_key(&session) {
                            self.receipts.discard(&session);
                            if let Ok(transcripts) = &self.transcripts {
                                transcripts.discard(&session);
                            }
                        }
                        Err(error.into_message())
                    }
                }
            }
            Request::Detach { session } => json(engine::detach_session(&self.engine, &session)?),
            Request::DetachAll => json(engine::detach_all(&self.engine)),
            Request::Attach {
                session,
                rows,
                cols,
                since_offset,
            } => json(engine::attach_session(
                &self.engine,
                &session,
                rows,
                cols,
                since_offset,
                self.sink(),
            )?),
            Request::AttachTracked { run_id, rows, cols } => json(engine::attach_tracked_session(
                &self.engine,
                &run_id,
                rows,
                cols,
                self.sink(),
            )),
            Request::Kill { session } => json(engine::kill_session(&self.engine, &session)?),
            Request::StopAll => json(engine::shutdown_sessions(&self.engine)?),
            Request::List => json(engine::list_sessions(&self.engine)?),
            Request::Context { session } => json(engine::session_context(&self.engine, &session)?),
            Request::Foreground { session } => json(crate::terminal::engine_foreground_fast(
                &self.engine,
                &session,
            )?),
            Request::ListeningPorts { session } => {
                json(engine::session_listening_ports(&self.engine, &session)?)
            }
            Request::ListeningPortsBatch { sessions } => json(
                engine::session_listening_ports_batch(&self.engine, &sessions)?,
            ),
            Request::Receipts => json(self.receipts.pending()),
            Request::Forget { session } => json(self.receipts.forget(&session)?),
            Request::Transcript {
                session,
                max_bytes,
                redact,
                run_id,
            } => json(match &self.transcripts {
                Ok(transcripts) => transcripts.read(&session, max_bytes, redact, run_id.as_deref()),
                Err(why) => TranscriptRead::Unreadable {
                    reason: format!("this host could not open its transcript store: {why}"),
                },
            }),
            Request::Telemetry { session } => {
                json(engine::session_telemetry(&self.engine, &session))
            }
            Request::SetAgentMeta { session, meta } => {
                self.engine.record_agent_meta_local(&session, meta);
                json(())
            }
            Request::OrchestrationSnapshot => json(engine::hosted_session_snapshot(&self.engine)),
            Request::Wakeups { session } => json(engine::reader_wakeups(&self.engine, &session)),
            Request::Size { session } => json(engine::pty_size(&self.engine, &session)?),
            Request::Hold { session } => {
                let hold = engine::hold_master(&self.engine, &session)?;
                if let Some(earlier) = self
                    .holds
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(session, hold)
                {
                    earlier.release();
                }
                json(())
            }
            Request::Release { session } => {
                let hold = self
                    .holds
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .remove(&session);
                if let Some(hold) = hold {
                    hold.release();
                }
                json(())
            }
            Request::Hello { .. }
            | Request::Retire
            | Request::Write { .. }
            | Request::Resize { .. }
            | Request::Ack { .. }
            | Request::Background { .. }
            | Request::SetProtected { .. }
            | Request::Limit { .. }
            | Request::Stall { .. } => Err("not a control request".into()),
        }
    }

    /// One request: keystrokes and resizes on the session's own lanes, the
    /// cheap bookkeeping inline, everything else on the control pool, so a
    /// close waiting out its hangup grace never holds up typing.
    fn dispatch(self: &Arc<Self>, conn: &Arc<Conn>, id: u64, request: Request, payload: Vec<u8>) {
        match request {
            Request::Hello { .. } | Request::Retire => conn.reply(
                id,
                Err("this connection has already introduced itself".into()),
            ),
            // Inline: a counter update under a short lock. Answered, so an
            // acknowledgement the window refuses is refused to the view, as
            // in-process.
            Request::Ack { session, bytes } => {
                conn.reply(
                    id,
                    engine::acknowledge_output(&self.engine, &session, bytes)
                        .map(|()| serde_json::Value::Null),
                );
            }
            Request::Background { sessions } => {
                engine::set_background_sessions(&self.engine, &sessions);
                conn.reply(id, json(()));
            }
            Request::SetProtected { session, protected } => {
                let updated = engine::set_session_protected(&self.engine, &session, protected);
                conn.reply(id, json(updated));
            }
            Request::Limit { limit } => {
                self.engine.set_session_limit(limit);
                conn.reply(id, json(self.engine.session_limit()));
            }
            Request::Stall { ms } => {
                self.engine
                    .set_output_stall_timeout(Duration::from_millis(ms));
                conn.reply(id, json(()));
            }
            Request::Write { session } => {
                let lane = match self.engine.input_lane(&session) {
                    Ok(lane) => lane,
                    Err(error) => return conn.reply(id, Err(error)),
                };
                let (host, reply_to) = (self.clone(), conn.clone());
                let queued = lane.spawn("terminal_write", move || {
                    let written = engine::write_pty_bytes(&host.engine, &session, &payload);
                    reply_to.reply(id, written.clone().map(|()| serde_json::Value::Null));
                    written
                });
                if let Err(error) = queued {
                    conn.reply(id, Err(error));
                }
            }
            Request::Resize {
                session,
                rows,
                cols,
            } => {
                let lane = match self.engine.geometry_lane(&session) {
                    Ok(lane) => lane,
                    Err(error) => return conn.reply(id, Err(error)),
                };
                let (host, reply_to) = (self.clone(), conn.clone());
                let queued = lane.spawn("terminal_resize", move || {
                    let resized = engine::resize_session(&host.engine, &session, rows, cols);
                    reply_to.reply(id, resized.clone().map(|()| serde_json::Value::Null));
                    resized
                });
                if let Err(error) = queued {
                    conn.reply(id, Err(error));
                }
            }
            request => {
                let operation = operation_label(&request);
                let (host, reply_to) = (self.clone(), conn.clone());
                let queued = self.engine.control.spawn(operation, move || {
                    let result = host.control(request);
                    let outcome = result.as_ref().map(|_| ()).map_err(Clone::clone);
                    reply_to.reply(id, result);
                    outcome
                });
                if let Err(error) = queued {
                    conn.reply(id, Err(error));
                }
            }
        }
    }

    /// The connection ended. If it was the current one, every session loses its
    /// view, exactly as a page reload would, and keeps running.
    fn disconnected(&self, conn: &Arc<Conn>) {
        conn.close();
        {
            let mut state = self
                .link
                .state
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if !state.current.as_ref().is_some_and(|c| Arc::ptr_eq(c, conn)) {
                return;
            }
            state.current = None;
            state.disconnecting = true;
            self.link.changed.notify_all();
        }
        struct Finish<'a>(&'a Host);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                {
                    let mut state = self
                        .0
                        .link
                        .state
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner);
                    state.disconnecting = false;
                    self.0.link.changed.notify_all();
                }
                // The host may now be idle; its idle clock starts from here,
                // not from whenever the accept loop next looks.
                self.0.wake.notify();
            }
        }
        let _finish = Finish(self);
        let detached = engine::detach_all(&self.engine);
        let holds = std::mem::take(&mut *self.holds.lock().unwrap_or_else(PoisonError::into_inner));
        for (_, hold) in holds {
            hold.release();
        }
        log::info!(target: "terminal_host", "the app disconnected; {detached} session(s) left running");
    }

    /// Schedules one non-blocking detached idle-shell reaper pass on the
    /// control pool when no pass is already in flight.
    fn spawn_idle_reaper_pass(self: &Arc<Self>, ttl: Duration) {
        if self
            .reap_in_flight
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_err()
        {
            return;
        }
        let host = self.clone();
        let queued = self.engine.control.spawn("host_idle_reaper", move || {
            struct ClearInFlight(Arc<Host>, bool);
            impl Drop for ClearInFlight {
                fn drop(&mut self) {
                    self.0.reap_in_flight.store(false, Ordering::Release);
                    if self.1 {
                        // Wake the accept loop immediately so an idle host
                        // starts its exit clock as soon as the last session
                        // has been reaped.
                        self.0.wake.notify();
                    }
                }
            }
            let mut guard = ClearInFlight(host.clone(), false);
            let candidates = engine::idle_reap_candidates(&host.engine, ttl);
            let mut reaped_any = false;
            for session_id in candidates {
                let reaped_origins = host.reaped_origins.clone();
                let sid_for_origin = session_id.clone();
                match engine::try_reap_idle_shell(&host.engine, &session_id, ttl, move || {
                    reaped_origins
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .insert(sid_for_origin, crate::terminal::KillOrigin::IdleReaper);
                }) {
                    Ok(true) => {
                        reaped_any = true;
                        log::info!(
                            target: "terminal_host",
                            "idle reaper closed detached plain shell '{session_id}'"
                        );
                    }
                    Ok(false) => {}
                    Err(error) => {
                        log::warn!(
                            target: "terminal_host",
                            "idle reaper could not finish closing '{session_id}': {error}"
                        );
                    }
                }
            }
            if reaped_any {
                if let Ok(transcripts) = &host.transcripts {
                    if !transcripts.flush(Duration::from_secs(3)) {
                        log::warn!(
                            target: "terminal_host",
                            "saved output was still being written after idle shell reap"
                        );
                    }
                }
                guard.1 = true;
            }
            Ok(())
        });
        if let Err(error) = queued {
            self.reap_in_flight.store(false, Ordering::Release);
            log::debug!(
                target: "terminal_host",
                "idle reaper sweep skipped because control pool was busy: {error}"
            );
        }
    }
}

fn operation_label(request: &Request) -> &'static str {
    match request {
        Request::Spawn { .. } => "host_spawn",
        Request::Kill { .. } => "host_kill",
        Request::StopAll => "host_stop_all",
        Request::Attach { .. } | Request::AttachTracked { .. } => "host_attach",
        Request::Context { .. } => "host_context",
        Request::Foreground { .. } => "host_foreground",
        Request::Transcript { .. } => "host_transcript",
        Request::Telemetry { .. } => "host_telemetry",
        Request::SetAgentMeta { .. } => "host_agent_meta",
        Request::OrchestrationSnapshot => "host_orchestration_snapshot",
        Request::List => "host_list",
        _ => "host_control",
    }
}

fn json(value: impl Serialize) -> Result<serde_json::Value, String> {
    serde_json::to_value(value).map_err(|e| e.to_string())
}

/// Serves one connection until it ends.
fn serve_connection(host: Arc<Host>, stream: UnixStream, introducing: Introducing) {
    if let Err(error) = prepare(&stream) {
        log::warn!(target: "terminal_host", "a connection could not be set up: {error}");
        return;
    }
    let conn = match Conn::new(&stream) {
        Ok(conn) => Arc::new(conn),
        Err(error) => {
            log::warn!(target: "terminal_host", "a connection could not be set up: {error}");
            return;
        }
    };
    let mut reader = BufReader::new(stream);
    let introduced = introduce(&host, &conn, &mut reader);
    drop(introducing);
    if !introduced {
        conn.close();
        return;
    }
    struct ActiveConn<'a>(&'a Host, &'a Arc<Conn>);
    impl Drop for ActiveConn<'_> {
        fn drop(&mut self) {
            self.0.disconnected(self.1);
        }
    }
    let _active = ActiveConn(&host, &conn);
    loop {
        let frame = match proto::read_frame(&mut reader) {
            Ok(Some(frame)) => frame,
            Ok(None) => break,
            Err(error) => {
                log::warn!(target: "terminal_host", "the app's connection ended: {error}");
                break;
            }
        };
        match proto::decode::<Envelope>(&frame.0) {
            Ok(envelope) => host.dispatch(&conn, envelope.id, envelope.request, frame.1),
            Err(error) => {
                // A frame this host cannot read means the two do not speak the
                // same protocol after all; carrying on would guess.
                log::warn!(target: "terminal_host", "an unreadable request ended the connection: {error}");
                break;
            }
        }
    }
}

/// What a host that has been granted a `Retire` answers a late hello with. The
/// app tells it from a refusal of the app itself, and starts another host.
pub(super) const RETIRING: &str = "This terminal host is retiring.";

/// The first frame: `hello` (become the connected app) or `retire`.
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
                    Err("Another Waylode window is connected to this terminal host.".into()),
                );
                return false;
            }
            conn.reply(
                id,
                json(Hello {
                    protocol: PROTOCOL,
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                    pid: std::process::id(),
                    sessions: host.session_count(),
                }),
            );
            if protocol != PROTOCOL {
                log::warn!(target: "terminal_host", "an app speaking protocol {protocol} (build {build}) was turned away; this host speaks {PROTOCOL}");
                return false;
            }
            if build != crate::updates::CURRENT_VERSION {
                log::info!(target: "terminal_host", "app build {build} connected to host build {}", crate::updates::CURRENT_VERSION);
            }
            state.current = Some(conn.clone());
            host.link.visits.fetch_add(1, Ordering::Release);
            host.link.changed.notify_all();
            drop(state);
            true
        }
        Request::Retire => {
            // Decided under the link lock, which a hello also takes before it
            // admits an app: either the app is connected and the retire is
            // refused, or the retire is set and the hello is.
            let state = host.link.wait_for_departing();
            let sessions = host.session_count();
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

fn prepare(stream: &UnixStream) -> std::io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_write_timeout(Some(WRITE_DEADLINE))?;
    // SAFETY: a valid descriptor, a correctly sized int option.
    let rc = unsafe {
        libc::setsockopt(
            stream.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_SNDBUF,
            (&SEND_BUFFER_BYTES as *const libc::c_int).cast(),
            std::mem::size_of::<libc::c_int>() as libc::socklen_t,
        )
    };
    if rc != 0 {
        log::debug!(target: "terminal_host", "the send buffer was left at its default: {}", std::io::Error::last_os_error());
    }
    Ok(())
}

/// Runs the host until it is idle long enough, retired, or signalled. Returns
/// the process exit code.
pub fn serve(config: ServeConfig) -> i32 {
    serve_with(config, Engine::default(), true)
}

#[cfg(test)]
pub(in crate::terminal) fn serve_for_unit_test(config: ServeConfig, engine: Engine) -> i32 {
    serve_with(config, engine, false)
}

fn serve_with(config: ServeConfig, engine: Engine, install_shutdown_hook: bool) -> i32 {
    if let Err(error) = crate::local_socket::private_dir(&config.dir) {
        eprintln!("waylode-ptyd: {error}");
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
                "waylode-ptyd: another terminal host (pid {:?}, build {:?}) already serves protocol {PROTOCOL} in {}",
                owner.pid,
                owner.version,
                config.dir.display()
            );
            return exit_code::OCCUPIED;
        }
        crate::daemon_lock::Acquire::Unavailable(error) => {
            eprintln!("waylode-ptyd: {error}");
            return exit_code::FAILED;
        }
    };
    let receipts = match Receipts::open(config.dir.join(super::RECEIPTS_DIR)) {
        Ok(receipts) => Arc::new(receipts),
        Err(error) => {
            eprintln!("waylode-ptyd: {error}");
            return exit_code::FAILED;
        }
    };
    let transcripts =
        Transcripts::open(config.dir.join(super::TRANSCRIPTS_DIR), Limits::default()).map(Arc::new);
    if let Err(error) = &transcripts {
        // Terminals still run; reads say why there is nothing to read.
        log::error!(target: "terminal_host", "session output will not be saved: {error}");
        eprintln!("waylode-ptyd: session output will not be saved: {error}");
    }
    let recovered = receipts.recover(&std::collections::HashSet::new());
    if recovered > 0 {
        log::warn!(target: "terminal_host", "{recovered} session(s) outlived by an earlier host were recorded as ended with it");
    }
    let socket = config.dir.join(super::socket_name(PROTOCOL));
    let listener = match crate::local_socket::bind_private(&socket, "terminal host socket") {
        Ok(listener) => listener,
        Err(error) => {
            eprintln!("waylode-ptyd: {error}");
            return exit_code::FAILED;
        }
    };
    let wake = match crate::local_socket::Wake::new() {
        Ok(wake) => wake,
        Err(error) => {
            eprintln!("waylode-ptyd: {error}");
            return exit_code::FAILED;
        }
    };
    let host = Arc::new(Host {
        engine,
        link: Arc::default(),
        receipts,
        transcripts,
        holds: Mutex::default(),
        retire: AtomicBool::new(false),
        wake,
        signalled: Arc::new(AtomicBool::new(false)),
        reaped_origins: Arc::new(Mutex::new(HashMap::new())),
        reap_in_flight: AtomicBool::new(false),
    });
    if install_shutdown_hook {
        let host = host.clone();
        crate::procguard::set_shutdown_hook(move || {
            log::info!(target: "terminal_host", "signalled: stopping every session");
            // Before the first session is stopped, so every exit says why.
            host.signalled.store(true, Ordering::SeqCst);
            if let Err(error) = engine::shutdown_sessions(&host.engine) {
                log::warn!(target: "terminal_host", "terminal shutdown incomplete: {error}");
            }
            // What the sessions printed while they were being stopped.
            if let Ok(transcripts) = &host.transcripts {
                if !transcripts.flush(Duration::from_secs(3)) {
                    log::warn!(target: "terminal_host", "saved output was still being written when the host stopped");
                }
            }
        });
    }
    log::info!(target: "terminal_host", "terminal host (protocol {PROTOCOL}, build {}) listening", crate::updates::CURRENT_VERSION);
    // SAFETY: `getuid` reads this process's real user id and cannot fail.
    let own = unsafe { libc::getuid() };
    let mut clock = IdleClock {
        since: Some(Instant::now()),
        visits_seen: 0,
    };
    let sweep_every = reap_sweep_interval(config.detached_shell_ttl);
    let mut last_reap_sweep: Option<Instant> = None;
    let code = loop {
        if let Some(wakeups) = &config.wakeups {
            wakeups.fetch_add(1, Ordering::Relaxed);
        }
        if host.retire.load(Ordering::Acquire) {
            log::info!(target: "terminal_host", "retired by a newer app");
            break exit_code::IDLE;
        }
        let now = Instant::now();
        let reap_in = if engine::has_detached_sessions(&host.engine) {
            let due = last_reap_sweep
                .map(|last| sweep_every.saturating_sub(now.saturating_duration_since(last)))
                .unwrap_or(Duration::ZERO);
            if due.is_zero() {
                last_reap_sweep = Some(now);
                host.spawn_idle_reaper_pass(config.detached_shell_ttl);
                Some(sweep_every)
            } else {
                Some(due)
            }
        } else {
            last_reap_sweep = None;
            None
        };
        let idle = host.link.is_idle() && host.session_count() == 0;
        let idle_for = clock.look(host.link.visits.load(Ordering::Acquire), idle, now);
        if idle_for.is_some_and(|idle_for| idle_for >= config.idle_exit) {
            log::info!(target: "terminal_host", "no app and no sessions for {:?}; exiting", config.idle_exit);
            break exit_code::IDLE;
        }
        let wait = accept_wait(idle_for, config.idle_exit, reap_in);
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
                    log::warn!(target: "terminal_host", "a connection from another user was refused");
                    continue;
                }
                // Counted before the next look at the idle clock; if the thread
                // cannot start, the closure drops the count with it.
                let introducing = Introducing::begin(&host);
                let host = host.clone();
                if let Err(error) = crate::supervisor::spawn_one_of_many(
                    "terminal-host-connection",
                    "terminal host connection",
                    move || serve_connection(host, stream, introducing),
                ) {
                    log::warn!(target: "terminal_host", "a connection could not be served: {error}");
                }
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::WouldBlock | std::io::ErrorKind::Interrupted
                ) => {}
            Err(error) => {
                log::error!(target: "terminal_host", "the terminal host stopped accepting: {error}");
                break exit_code::FAILED;
            }
        }
    };
    drop(listener);
    // The shutdown hook holds the host for the life of the process, so the
    // store is stopped here, not by a drop: what is queued is written first.
    if let Ok(transcripts) = &host.transcripts {
        transcripts.shutdown();
    }
    // Only a socket, and only ours: a successor binding the path after this
    // host decided to go must keep it, and nothing but this host binds it
    // while the lock is held.
    let _ = std::fs::remove_file(&socket);
    code
}

#[cfg(test)]
mod tests {
    use super::{mark_signalled, HOST_SIGNALLED};
    use crate::terminal::session_ledger::{ExitFacts, NewSessionRow, SessionLedger};
    use crate::terminal::TerminalExitPayload;
    use crate::workbench::conversation::Transcript;

    const UUID: &str = "6f1c2a7e-0d4b-4c1e-9a55-3b0e8f2d9c11";

    /// The exit the signal hook's stop produces: GitPulse's own close of the
    /// session, reaped, with the hangup it sent.
    fn stopped_by_host() -> TerminalExitPayload {
        TerminalExitPayload {
            id: "term-1-1".into(),
            exit_code: None,
            signal: "Hangup: 1".into(),
            error: None,
            reaped: true,
            ended_by_gitpulse: true,
        }
    }

    fn offered_after(payload: &TerminalExitPayload) -> usize {
        let dir = tempfile::tempdir().unwrap();
        let ledger = SessionLedger::in_memory();
        let cwd = dir.path().to_string_lossy().into_owned();
        ledger.record_spawn(NewSessionRow {
            terminal_id: payload.id.clone(),
            launcher: "claude".into(),
            native_id: Some(UUID.into()),
            repo_path: cwd.clone(),
            start_dir: None,
            cwd,
            mode: None,
            reopen_row_id: None,
            parent_row_id: None,
        });
        ledger.record_exit(
            &payload.id,
            ExitFacts {
                ended_by_gitpulse: payload.ended_by_gitpulse,
                exit_code: payload.exit_code,
                signal: Some(payload.signal.as_str()).filter(|s| !s.is_empty()),
                error: payload.error.as_deref(),
                reaped: payload.reaped,
            },
        );
        ledger.view_with(|_, _| Transcript::Found).reopenable_count
    }

    /// A macOS restart or logout stops the host with a signal, and the hook
    /// ends every agent itself. Those agents must be offered after the
    /// restart: the person asked for none of it.
    #[test]
    fn agents_the_host_stops_on_a_system_signal_are_offered_after_the_restart() {
        let mut payload = stopped_by_host();
        mark_signalled(&mut payload, true);
        assert_eq!(payload.error.as_deref(), Some(HOST_SIGNALLED));
        assert_eq!(offered_after(&payload), 1, "a signalled stop is offered");
    }

    /// Without the reason the same exit is GitPulse's own close, which is
    /// withdrawn: the shape that lost every agent on a normal restart.
    #[test]
    fn the_same_stop_without_the_signal_is_a_close_and_is_not_offered() {
        let mut payload = stopped_by_host();
        mark_signalled(&mut payload, false);
        assert_eq!(payload.error, None);
        assert_eq!(offered_after(&payload), 0);
    }

    /// The defect: the accept loop woke every 250 ms to ask whether it was
    /// time to exit, four wakeups a second in a host doing nothing. An idle host
    /// now sleeps until its exit is due.
    #[test]
    fn an_idle_host_sleeps_until_it_is_due_to_exit() {
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::{mpsc, Arc};
        use std::time::{Duration, Instant};
        let dir = tempfile::Builder::new()
            .prefix("ut")
            .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap();
        let wakeups = Arc::new(AtomicU64::new(0));
        let config = super::ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit: Duration::from_millis(1500),
            detached_shell_ttl: super::DEFAULT_DETACHED_SHELL_TTL,
            wakeups: Some(wakeups.clone()),
        };
        let (done, exited) = mpsc::channel();
        let started = Instant::now();
        crate::supervisor::spawn_one_of_many("unit-idle-ptyd", "unit test idle host", move || {
            let _ = done.send(super::serve_for_unit_test(
                config,
                crate::terminal::Engine::default(),
            ));
        })
        .unwrap();
        let code = exited.recv_timeout(Duration::from_secs(20)).unwrap();
        let lived = started.elapsed();
        assert_eq!(code, super::exit_code::IDLE);
        assert!(
            lived >= Duration::from_millis(1500),
            "exited before it was idle long enough: {lived:?}"
        );
        let laps = wakeups.load(Ordering::Relaxed);
        assert!(laps <= 3, "the accept loop woke {laps} times in {lived:?}");
    }

    /// The defect: an app that joined and left inside one idle sleep did not
    /// restart the idle clock (the loop saw an idle host both before and after
    /// the visit), so the host exited at its original deadline, possibly the
    /// moment the app left. The clock now restarts for every visit.
    #[test]
    fn an_app_visit_inside_one_idle_sleep_restarts_the_idle_clock() {
        use crate::terminal::host::proto::{decode, read_frame, write_frame, Envelope, Request};
        use std::os::unix::net::UnixStream;
        use std::sync::mpsc;
        use std::time::{Duration, Instant};
        let dir = tempfile::Builder::new()
            .prefix("ut")
            .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap();
        let idle_exit = Duration::from_millis(2000);
        let config = super::ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit,
            detached_shell_ttl: super::DEFAULT_DETACHED_SHELL_TTL,
            wakeups: None,
        };
        let (done, exited) = mpsc::channel();
        crate::supervisor::spawn_one_of_many(
            "unit-visit-ptyd",
            "unit test visited host",
            move || {
                let _ = done.send(super::serve_for_unit_test(
                    config,
                    crate::terminal::Engine::default(),
                ));
            },
        )
        .unwrap();
        let socket = dir
            .path()
            .join(crate::terminal::host::socket_name(super::PROTOCOL));
        let bound_by = Instant::now() + Duration::from_secs(10);
        while !socket.exists() && Instant::now() < bound_by {
            std::thread::sleep(Duration::from_millis(100));
        }
        assert!(socket.exists(), "the host never bound its socket");
        // Three quarters of the idle limit pass before the visit.
        std::thread::sleep(Duration::from_millis(1500));
        {
            let mut stream = UnixStream::connect(&socket).unwrap();
            let hello = Envelope {
                id: 1,
                request: Request::Hello {
                    protocol: super::PROTOCOL,
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                },
            };
            write_frame(&mut stream, &hello, &[]).unwrap();
            let (reply, _) = read_frame(&mut stream).unwrap().unwrap();
            assert!(decode::<serde_json::Value>(&reply)
                .unwrap()
                .get("ok")
                .is_some());
            // Short enough that the original deadline (500 ms away) is still
            // ahead when the app leaves.
            std::thread::sleep(Duration::from_millis(150));
        }
        let left = Instant::now();
        let code = exited.recv_timeout(Duration::from_secs(20)).unwrap();
        let after_leaving = left.elapsed();
        assert_eq!(code, super::exit_code::IDLE);
        assert!(
            after_leaving >= idle_exit - Duration::from_millis(300),
            "the host exited {after_leaving:?} after the app left; its idle clock did not restart"
        );
    }

    /// The visit counter alone: a visit that began and ended between two looks
    /// (idle on both) restarts the clock, which nothing else in the loop does
    /// once the connection's own wakes have been and gone.
    #[test]
    fn a_visit_between_two_looks_restarts_the_idle_clock_on_its_own() {
        use std::time::{Duration, Instant};
        let start = Instant::now();
        let mut clock = super::IdleClock::default();
        assert_eq!(clock.look(0, true, start), Some(Duration::ZERO));
        assert_eq!(
            clock.look(0, true, start + Duration::from_secs(9)),
            Some(Duration::from_secs(9)),
            "no visit: the clock runs"
        );
        // Idle again, one visit later: the app came and went unseen.
        assert_eq!(
            clock.look(1, true, start + Duration::from_secs(10)),
            Some(Duration::ZERO),
            "a visit since the last look did not restart the idle clock"
        );
        assert_eq!(clock.look(1, false, start + Duration::from_secs(11)), None);
    }

    /// The departure wake alone: an app leaving must make the loop look at once
    /// (`Finish` in `disconnected`). Without it the idle clock starts up to
    /// `ACTIVE_LOOK` late, which a host with a long idle limit never shows.
    #[test]
    fn an_app_leaving_makes_the_accept_loop_look_at_once() {
        use crate::test_support::env::wait_until;
        use std::sync::atomic::{AtomicU64, Ordering};
        use std::sync::Arc;
        use std::time::Duration;
        let laps = Arc::new(AtomicU64::new(0));
        // Long enough that the loop's own look is ACTIVE_LOOK away.
        let host = start_host(Duration::from_secs(60), Some(laps.clone()));
        let mut stream = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        send_hello(&mut stream);
        assert!(read_reply(&mut stream).is_some_and(|r| r.get("ok").is_some()));
        // The laps the connection itself caused have happened by now; the next
        // timed look is two seconds off.
        assert!(wait_until(Duration::from_secs(5), || {
            let before = laps.load(Ordering::Relaxed);
            std::thread::sleep(Duration::from_millis(150));
            laps.load(Ordering::Relaxed) == before
        }));
        let before = laps.load(Ordering::Relaxed);
        drop(stream);
        assert!(
            wait_until(super::ACTIVE_LOOK / 2, || {
                laps.load(Ordering::Relaxed) > before
            }),
            "the accept loop did not look when the app left"
        );
    }

    /// What the wait must keep: an idle host's wait ends when its exit is due,
    /// and one with an app or sessions still looks again soon enough for the
    /// idle clock to start on time.
    #[test]
    fn the_accept_wait_is_the_time_left_when_idle_and_a_short_look_otherwise() {
        use std::time::Duration;
        let limit = Duration::from_secs(30);
        assert_eq!(
            super::accept_wait(Some(Duration::from_secs(10)), limit, None),
            Duration::from_secs(20)
        );
        assert_eq!(
            super::accept_wait(Some(limit + Duration::from_secs(1)), limit, None),
            Duration::from_millis(10),
            "an exit already due is not waited for"
        );
        assert_eq!(
            super::accept_wait(None, limit, None),
            Duration::from_secs(2)
        );
        assert_eq!(
            super::accept_wait(None, Duration::from_millis(500), None),
            Duration::from_millis(250),
            "a short limit is looked at within half of it"
        );
        assert_eq!(
            super::accept_wait(None, limit, Some(Duration::from_millis(300))),
            Duration::from_millis(300),
            "a nearer reaper pass bounds the active wait"
        );
        assert_eq!(
            super::accept_wait(None, limit, Some(Duration::ZERO)),
            Duration::from_millis(10),
            "a due reaper pass is not waited for"
        );
    }

    /// The defect: a granted `Retire` only set a flag, which the accept loop
    /// found at its next look. An idle host sleeps until its exit is due, so a
    /// retired host lingered (holding its lock and protocol socket) for the
    /// whole idle limit. The grant now wakes the loop, and the host ends at once.
    #[test]
    fn a_granted_retire_ends_a_host_asleep_until_its_idle_exit() {
        use crate::terminal::host::proto::{decode, read_frame, write_frame, Envelope, Request};
        use crate::test_support::env::{coverage_relaxed, wait_until};
        use std::os::unix::net::UnixStream;
        use std::sync::mpsc;
        use std::time::Duration;
        let dir = tempfile::Builder::new()
            .prefix("ut")
            .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap();
        // Far past the test's own limit: only the wake can end the host in time.
        let config = super::ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit: Duration::from_secs(120),
            detached_shell_ttl: super::DEFAULT_DETACHED_SHELL_TTL,
            wakeups: None,
        };
        let (done, exited) = mpsc::channel();
        crate::supervisor::spawn_one_of_many(
            "unit-retire-ptyd",
            "unit test retired host",
            move || {
                let _ = done.send(super::serve_for_unit_test(
                    config,
                    crate::terminal::Engine::default(),
                ));
            },
        )
        .unwrap();
        let socket = dir
            .path()
            .join(crate::terminal::host::socket_name(super::PROTOCOL));
        assert!(
            wait_until(Duration::from_secs(10), || socket.exists()),
            "the host never bound its socket"
        );
        let mut stream = UnixStream::connect(&socket).unwrap();
        write_frame(
            &mut stream,
            &Envelope {
                id: 1,
                request: Request::Retire,
            },
            &[],
        )
        .unwrap();
        let (reply, _) = read_frame(&mut stream).unwrap().unwrap();
        let reply = decode::<serde_json::Value>(&reply).unwrap();
        assert_eq!(
            reply.pointer("/ok/retired"),
            Some(&serde_json::Value::Bool(true)),
            "an idle host with no app grants the retire: {reply}"
        );
        let code = exited
            .recv_timeout(coverage_relaxed(Duration::from_secs(10)))
            .expect("the retired host kept sleeping until its idle exit");
        assert_eq!(code, super::exit_code::IDLE);
    }

    /// A host served on a private socket, for the tests that speak to it.
    struct TestHost {
        _dir: tempfile::TempDir,
        socket: std::path::PathBuf,
        exited: std::sync::mpsc::Receiver<i32>,
    }

    fn start_host(
        idle_exit: std::time::Duration,
        wakeups: Option<std::sync::Arc<std::sync::atomic::AtomicU64>>,
    ) -> TestHost {
        use crate::test_support::env::wait_until;
        use std::time::Duration;
        let dir = tempfile::Builder::new()
            .prefix("ut")
            .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap();
        let config = super::ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit,
            detached_shell_ttl: super::DEFAULT_DETACHED_SHELL_TTL,
            wakeups,
        };
        let (done, exited) = std::sync::mpsc::channel();
        crate::supervisor::spawn_one_of_many("unit-host-ptyd", "unit test host", move || {
            let _ = done.send(super::serve_for_unit_test(
                config,
                crate::terminal::Engine::default(),
            ));
        })
        .unwrap();
        let socket = dir
            .path()
            .join(crate::terminal::host::socket_name(super::PROTOCOL));
        assert!(
            wait_until(Duration::from_secs(10), || socket.exists()),
            "the host never bound its socket"
        );
        TestHost {
            _dir: dir,
            socket,
            exited,
        }
    }

    fn send_hello(stream: &mut std::os::unix::net::UnixStream) {
        use crate::terminal::host::proto::{write_frame, Envelope, Request};
        let hello = Envelope {
            id: 1,
            request: Request::Hello {
                protocol: super::PROTOCOL,
                build: crate::updates::CURRENT_VERSION.to_owned(),
            },
        };
        // A host that has already gone is the failure the callers assert on.
        let _ = write_frame(stream, &hello, &[]);
    }

    fn read_reply(stream: &mut std::os::unix::net::UnixStream) -> Option<serde_json::Value> {
        use crate::terminal::host::proto::{decode, read_frame};
        read_frame(stream)
            .ok()
            .flatten()
            .map(|(reply, _)| decode::<serde_json::Value>(&reply).unwrap())
    }

    /// The defect: an accepted connection was not counted until its hello
    /// completed. A host whose idle deadline fell between the accept and a
    /// slow hello (up to `HELLO_DEADLINE` later) found itself idle, exited, and
    /// then answered the hello OK. The connection now keeps the host alive from
    /// the moment it is accepted.
    #[test]
    fn a_connection_still_introducing_itself_keeps_the_host_alive_past_its_idle_exit() {
        use crate::test_support::env::wait_until;
        use std::sync::mpsc::TryRecvError;
        use std::time::Duration;
        let idle_exit = Duration::from_millis(300);
        let host = start_host(idle_exit, None);
        let mut stream = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        // Several idle limits pass between the connect and the hello. Not
        // scaled: it is a delay, and the hello must still beat HELLO_DEADLINE.
        std::thread::sleep(Duration::from_millis(1500));
        send_hello(&mut stream);
        let reply = read_reply(&mut stream);
        assert_eq!(
            host.exited.try_recv(),
            Err(TryRecvError::Empty),
            "the host exited while a connection was still introducing itself (hello reply: {reply:?})"
        );
        assert!(
            reply.as_ref().is_some_and(|r| r.get("ok").is_some()),
            "the hello was not answered OK: {reply:?}"
        );
        // Once the app leaves, the host ends as it always did.
        drop(stream);
        let mut code = None;
        assert!(wait_until(Duration::from_secs(10), || {
            code = host.exited.try_recv().ok();
            code.is_some()
        }));
        assert_eq!(code, Some(super::exit_code::IDLE));
    }

    /// The defect: a granted `Retire` ended the host while another accepted
    /// connection was about to say hello, and nothing stopped that hello being
    /// answered OK. A retired host admits no app.
    #[test]
    fn a_hello_after_a_granted_retire_is_refused() {
        use crate::terminal::host::proto::{write_frame, Envelope, Request};
        use crate::test_support::env::coverage_relaxed;
        use std::time::Duration;
        let host = start_host(Duration::from_secs(120), None);
        // Accepted first (the backlog is in order), then silent.
        let mut late = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        let mut retirer = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        write_frame(
            &mut retirer,
            &Envelope {
                id: 1,
                request: Request::Retire,
            },
            &[],
        )
        .unwrap();
        let granted = read_reply(&mut retirer).expect("the retire was not answered");
        assert_eq!(
            granted.pointer("/ok/retired"),
            Some(&serde_json::Value::Bool(true))
        );
        assert_eq!(
            host.exited
                .recv_timeout(coverage_relaxed(Duration::from_secs(10))),
            Ok(super::exit_code::IDLE)
        );
        send_hello(&mut late);
        let reply = read_reply(&mut late);
        assert!(
            reply.as_ref().is_some_and(|r| r.get("ok").is_none()),
            "a retired host admitted an app: {reply:?}"
        );
    }

    /// A reason the session already carries is kept.
    #[test]
    fn a_signalled_exit_keeps_an_error_it_already_has() {
        let mut payload = stopped_by_host();
        payload.error = Some("PTY reader failed: x".into());
        mark_signalled(&mut payload, true);
        assert_eq!(payload.error.as_deref(), Some("PTY reader failed: x"));
    }

    fn start_host_with_ttl(
        idle_exit: std::time::Duration,
        detached_shell_ttl: std::time::Duration,
    ) -> TestHost {
        use crate::test_support::env::wait_until;
        use std::time::Duration;
        let dir = tempfile::Builder::new()
            .prefix("ut")
            .tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap())
            .unwrap();
        let config = super::ServeConfig {
            dir: dir.path().to_path_buf(),
            idle_exit,
            detached_shell_ttl,
            wakeups: None,
        };
        let (done, exited) = std::sync::mpsc::channel();
        crate::supervisor::spawn_one_of_many(
            "unit-reaper-ptyd",
            "unit test reaper host",
            move || {
                let _ = done.send(super::serve_for_unit_test(
                    config,
                    crate::terminal::Engine::default(),
                ));
            },
        )
        .unwrap();
        let socket = dir
            .path()
            .join(crate::terminal::host::socket_name(super::PROTOCOL));
        assert!(
            wait_until(Duration::from_secs(10), || socket.exists()),
            "the host never bound its socket"
        );
        TestHost {
            _dir: dir,
            socket,
            exited,
        }
    }

    fn temp_git_repo() -> tempfile::TempDir {
        let repo = tempfile::tempdir().unwrap();
        let status = std::process::Command::new("git")
            .args(["init", "-q"])
            .current_dir(repo.path())
            .status()
            .expect("git init must succeed");
        assert!(status.success(), "git init failed");
        crate::test_support::trust_repo(repo.path());
        repo
    }

    /// Sends one request and reads frames until the matching reply arrives,
    /// skipping asynchronous host notifications (`Output`, `Exit`, etc.).
    fn rpc(
        stream: &mut std::os::unix::net::UnixStream,
        id: u64,
        request: crate::terminal::host::proto::Request,
        payload: &[u8],
    ) -> serde_json::Value {
        use crate::terminal::host::proto::{decode, read_frame, write_frame, Envelope};
        write_frame(stream, &Envelope { id, request }, payload).unwrap();
        loop {
            let (raw, _) = read_frame(stream)
                .expect("read_frame failed")
                .expect("host closed socket before replying");
            let val = decode::<serde_json::Value>(&raw).unwrap();
            if val.get("id").and_then(|v| v.as_u64()) == Some(id) {
                return val;
            }
        }
    }

    fn plain_shell_request(
        session_id: &str,
        repo: &std::path::Path,
        run_id: Option<&str>,
        child_launcher: Option<&str>,
    ) -> crate::terminal::SpawnRequest {
        crate::terminal::SpawnRequest {
            session_id: session_id.to_owned(),
            place: crate::terminal::Place::Repo {
                repo_path: repo.to_string_lossy().into_owned(),
                start_dir: None,
            },
            rows: 24,
            cols: 80,
            program: Some("/bin/sh".into()),
            args: None,
            env: None,
            run_id: run_id.map(str::to_owned),
            parent_session_id: None,
            child_launcher: child_launcher.map(str::to_owned),
            child_title: None,
            token_hash_hex: None,
            isolation: None,
        }
    }

    fn listed_ids(reply: &serde_json::Value) -> Vec<String> {
        reply
            .pointer("/ok")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|item| item.get("id").and_then(|s| s.as_str()).map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// A detached plain shell sitting idle past `detached_shell_ttl` is reaped
    /// with a durable `KillOrigin::IdleReaper` receipt, allowing the host to
    /// exit via `idle_exit` once no sessions remain.
    #[test]
    fn detached_idle_plain_shell_is_reaped_with_idle_reaper_receipt_and_host_exits() {
        use crate::terminal::host::proto::Request;
        use crate::terminal::host::receipts::Receipts;
        use crate::terminal::KillOrigin;
        use std::time::Duration;

        let repo = temp_git_repo();
        let host = start_host_with_ttl(Duration::from_millis(800), Duration::from_millis(1000));
        {
            let mut stream = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
            let hello = rpc(
                &mut stream,
                1,
                Request::Hello {
                    protocol: super::PROTOCOL,
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                },
                &[],
            );
            assert!(hello.get("ok").is_some(), "hello failed: {hello}");

            let spawned = rpc(
                &mut stream,
                2,
                Request::Spawn {
                    request: plain_shell_request("term-9001-1", repo.path(), None, None),
                },
                &[],
            );
            assert!(spawned.get("ok").is_some(), "spawn failed: {spawned}");

            // Give the shell a moment to settle into its prompt before detaching.
            std::thread::sleep(Duration::from_millis(200));

            let detached = rpc(
                &mut stream,
                3,
                Request::Detach {
                    session: "term-9001-1".into(),
                },
                &[],
            );
            assert!(detached.get("ok").is_some(), "detach failed: {detached}");
        }

        // With the app disconnected and the idle shell reaped after TTL, the
        // host should exit cleanly via `idle_exit`.
        let code = host
            .exited
            .recv_timeout(Duration::from_secs(15))
            .expect("host did not reap idle detached shell and idle-exit");
        assert_eq!(code, super::exit_code::IDLE);

        // Durable receipt must carry `KillOrigin::IdleReaper`.
        let receipts =
            Receipts::open(host._dir.path().join(crate::terminal::host::RECEIPTS_DIR)).unwrap();
        let drained = receipts.pending();
        let receipt = drained
            .iter()
            .find(|r| r.payload.id == "term-9001-1")
            .expect("expected durable exit receipt for reaped idle shell");
        assert!(receipt.ended_by_gitpulse);
        assert_eq!(receipt.kill_origin, Some(KillOrigin::IdleReaper));
    }

    /// A detached plain shell running either a foreground command or a
    /// background job is never reaped.
    #[test]
    fn detached_shell_with_foreground_or_background_job_is_not_reaped() {
        use crate::terminal::host::proto::Request;
        use crate::test_support::env::wait_until;
        use std::time::Duration;

        let repo = temp_git_repo();
        let host = start_host_with_ttl(Duration::from_secs(60), Duration::from_millis(1000));
        let mut stream = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        let mut req_id = 1u64;
        let mut next = || {
            let id = req_id;
            req_id += 1;
            id
        };

        assert!(rpc(
            &mut stream,
            next(),
            Request::Hello {
                protocol: super::PROTOCOL,
                build: crate::updates::CURRENT_VERSION.to_owned(),
            },
            &[],
        )
        .get("ok")
        .is_some());

        for id in ["term-9002-1", "term-9002-2"] {
            let reply = rpc(
                &mut stream,
                next(),
                Request::Spawn {
                    request: plain_shell_request(id, repo.path(), None, None),
                },
                &[],
            );
            assert!(reply.get("ok").is_some(), "spawn {id} failed: {reply}");
        }

        // Start a foreground command in term-9002-1 and a background job in term-9002-2.
        assert!(rpc(
            &mut stream,
            next(),
            Request::Write {
                session: "term-9002-1".into(),
            },
            b"sleep 30\n",
        )
        .get("ok")
        .is_some());
        assert!(rpc(
            &mut stream,
            next(),
            Request::Write {
                session: "term-9002-2".into(),
            },
            b"sleep 30 &\n",
        )
        .get("ok")
        .is_some());

        // Wait until process inspection observes busy/jobs before detaching.
        assert!(
            wait_until(Duration::from_secs(5), || {
                let fg = rpc(
                    &mut stream,
                    next(),
                    Request::Context {
                        session: "term-9002-1".into(),
                    },
                    &[],
                );
                let bg = rpc(
                    &mut stream,
                    next(),
                    Request::Context {
                        session: "term-9002-2".into(),
                    },
                    &[],
                );
                fg.pointer("/ok/busy") == Some(&serde_json::Value::Bool(true))
                    && bg.pointer("/ok/jobs") == Some(&serde_json::Value::Bool(true))
            }),
            "expected OS context probe to detect foreground command and background job"
        );

        for id in ["term-9002-1", "term-9002-2"] {
            assert!(rpc(
                &mut stream,
                next(),
                Request::Detach { session: id.into() },
                &[],
            )
            .get("ok")
            .is_some());
        }

        // Wait well past 2x TTL and verify both shells remain alive.
        std::thread::sleep(Duration::from_millis(2400));
        let listed = listed_ids(&rpc(&mut stream, next(), Request::List, &[]));
        assert!(
            listed.contains(&"term-9002-1".to_owned()),
            "foreground command shell was wrongly reaped: {listed:?}"
        );
        assert!(
            listed.contains(&"term-9002-2".to_owned()),
            "background job shell was wrongly reaped: {listed:?}"
        );

        let _ = rpc(&mut stream, next(), Request::StopAll, &[]);
    }

    /// Detached agent sessions, tracked task runs, and protected plain shells
    /// are never reaped; unprotecting a plain shell allows it to be reaped.
    #[test]
    fn detached_agent_tracked_and_protected_shells_are_spared() {
        use crate::terminal::host::proto::Request;
        use crate::terminal::KillOrigin;
        use crate::test_support::env::wait_until;
        use std::time::Duration;

        let repo = temp_git_repo();
        let host = start_host_with_ttl(Duration::from_secs(60), Duration::from_millis(1000));
        let mut stream = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        let mut req_id = 1u64;
        let mut next = || {
            let id = req_id;
            req_id += 1;
            id
        };

        assert!(rpc(
            &mut stream,
            next(),
            Request::Hello {
                protocol: super::PROTOCOL,
                build: crate::updates::CURRENT_VERSION.to_owned(),
            },
            &[],
        )
        .get("ok")
        .is_some());

        assert!(rpc(
            &mut stream,
            next(),
            Request::Spawn {
                request: plain_shell_request("term-9003-1", repo.path(), None, Some("claude")),
            },
            &[],
        )
        .get("ok")
        .is_some());
        assert!(rpc(
            &mut stream,
            next(),
            Request::Spawn {
                request: plain_shell_request("term-9003-2", repo.path(), Some("run-42"), None),
            },
            &[],
        )
        .get("ok")
        .is_some());
        assert!(rpc(
            &mut stream,
            next(),
            Request::Spawn {
                request: plain_shell_request("term-9003-3", repo.path(), None, None),
            },
            &[],
        )
        .get("ok")
        .is_some());

        assert!(rpc(
            &mut stream,
            next(),
            Request::SetProtected {
                session: "term-9003-3".into(),
                protected: true,
            },
            &[],
        )
        .get("ok")
        .is_some());

        std::thread::sleep(Duration::from_millis(200));
        for id in ["term-9003-1", "term-9003-2", "term-9003-3"] {
            assert!(rpc(
                &mut stream,
                next(),
                Request::Detach { session: id.into() },
                &[],
            )
            .get("ok")
            .is_some());
        }

        // Wait past 2x TTL: all three must remain alive.
        std::thread::sleep(Duration::from_millis(2400));
        let listed = listed_ids(&rpc(&mut stream, next(), Request::List, &[]));
        assert!(
            listed.contains(&"term-9003-1".to_owned()),
            "agent session was wrongly reaped: {listed:?}"
        );
        assert!(
            listed.contains(&"term-9003-2".to_owned()),
            "tracked task run was wrongly reaped: {listed:?}"
        );
        assert!(
            listed.contains(&"term-9003-3".to_owned()),
            "protected plain shell was wrongly reaped: {listed:?}"
        );

        // Unprotecting the plain shell makes it eligible for reaping.
        assert!(rpc(
            &mut stream,
            next(),
            Request::SetProtected {
                session: "term-9003-3".into(),
                protected: false,
            },
            &[],
        )
        .get("ok")
        .is_some());

        assert!(
            wait_until(Duration::from_secs(10), || {
                let ids = listed_ids(&rpc(&mut stream, next(), Request::List, &[]));
                !ids.contains(&"term-9003-3".to_owned())
            }),
            "unprotected idle plain shell was not reaped"
        );

        let receipts = rpc(&mut stream, next(), Request::Receipts, &[]);
        let found = receipts
            .pointer("/ok")
            .and_then(|v| v.as_array())
            .and_then(|arr| {
                arr.iter().find(|r| {
                    r.pointer("/payload/id").and_then(|s| s.as_str()) == Some("term-9003-3")
                })
            })
            .cloned()
            .expect("expected receipt for reaped unprotected shell");
        assert_eq!(
            found.get("kill_origin"),
            Some(&serde_json::to_value(KillOrigin::IdleReaper).unwrap())
        );

        let _ = rpc(&mut stream, next(), Request::StopAll, &[]);
    }

    /// Re-attaching a detached plain shell clears its detach timestamp and
    /// prevents it from being reaped.
    #[test]
    fn reattaching_detached_plain_shell_cancels_reaping() {
        use crate::terminal::host::proto::Request;
        use std::time::Duration;

        let repo = temp_git_repo();
        let host = start_host_with_ttl(Duration::from_secs(60), Duration::from_millis(1200));
        let mut stream = std::os::unix::net::UnixStream::connect(&host.socket).unwrap();
        let mut req_id = 1u64;
        let mut next = || {
            let id = req_id;
            req_id += 1;
            id
        };

        assert!(rpc(
            &mut stream,
            next(),
            Request::Hello {
                protocol: super::PROTOCOL,
                build: crate::updates::CURRENT_VERSION.to_owned(),
            },
            &[],
        )
        .get("ok")
        .is_some());

        assert!(rpc(
            &mut stream,
            next(),
            Request::Spawn {
                request: plain_shell_request("term-9004-1", repo.path(), None, None),
            },
            &[],
        )
        .get("ok")
        .is_some());

        std::thread::sleep(Duration::from_millis(150));
        assert!(rpc(
            &mut stream,
            next(),
            Request::Detach {
                session: "term-9004-1".into(),
            },
            &[],
        )
        .get("ok")
        .is_some());

        // Re-attach before TTL expires.
        std::thread::sleep(Duration::from_millis(400));
        assert!(rpc(
            &mut stream,
            next(),
            Request::Attach {
                session: "term-9004-1".into(),
                rows: 24,
                cols: 80,
            },
            &[],
        )
        .get("ok")
        .is_some());

        // Wait well past the original detach TTL: session must remain alive.
        std::thread::sleep(Duration::from_millis(2000));
        let listed = listed_ids(&rpc(&mut stream, next(), Request::List, &[]));
        assert!(
            listed.contains(&"term-9004-1".to_owned()),
            "re-attached shell was wrongly reaped: {listed:?}"
        );

        let _ = rpc(&mut stream, next(), Request::StopAll, &[]);
    }
}
