// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Hosts of earlier versions that are slow, refuse, say nothing or are gone, and
//! what the session ledger makes of each. The app's own host is a real one; the
//! earlier host is a fake of protocol 5 in the same folder, which goes the same
//! way as one in the folder of an earlier version.

use super::*;
use crate::terminal::host::legacy::LegacyStatus;
use crate::terminal::host::proto::{decode, read_frame, write_frame};
use crate::terminal::session_ledger::{
    NewSessionRow, Resumes, SessionLedger, SessionLedgerView, OLDER_HOST_REASON,
    SESSION_LEDGER_FILE, UNVERIFIED_HOST_REASON,
};
use crate::terminal::TerminalSessions;
use crate::workbench::conversation;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::UnixListener;
use std::path::Path;

const EARLIER: u32 = 5;
pub(crate) const SESSION: &str = "term-earlier";
const CONVERSATION: &str = "11111111-2222-4333-8444-555555555555";
/// The task run of [`SESSION`].
pub(crate) const RUN: &str = "run-earlier";

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Manner {
    Answers,
    /// As [`Manner::Answers`], but its agent has exited.
    AnswersEnded,
    Refuses,
    /// Hangs: what it was asked waits until it behaves otherwise.
    SaysNothing,
}

/// How often a hanging host looks whether it still hangs.
const HANGING: Duration = Duration::from_millis(100);
/// Enough for a question just asked to be waiting for its turn.
const UNDER_WAY: Duration = Duration::from_millis(300);

/// A host of an earlier protocol that runs [`SESSION`], until it is dropped. Its socket
/// file stays, as a host that dies leaves it.
pub(crate) struct EarlierHost {
    socket: PathBuf,
    manner: Arc<Mutex<Manner>>,
    gone: Arc<AtomicBool>,
    /// Requests received.
    asked: Arc<AtomicUsize>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl EarlierHost {
    pub(crate) fn start(dir: &Path, manner: Manner) -> Self {
        Self::start_on(EARLIER, dir, manner)
    }

    fn start_on(protocol: u32, dir: &Path, manner: Manner) -> Self {
        let socket = dir.join(crate::terminal::host::socket_name(protocol));
        let listener =
            crate::procguard::with_inheritance_lock(|| UnixListener::bind(&socket)).unwrap();
        let gone = Arc::new(AtomicBool::new(false));
        let manner = Arc::new(Mutex::new(manner));
        let asked = Arc::new(AtomicUsize::new(0));
        let (leaving, behaves, counted) = (gone.clone(), manner.clone(), asked.clone());
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if leaving.load(Ordering::Acquire) {
                    return;
                }
                let stream = stream.unwrap();
                let (behaves, leaving, counted) =
                    (behaves.clone(), leaving.clone(), counted.clone());
                std::thread::spawn(move || serve(protocol, stream, &behaves, &leaving, &counted));
            }
        });
        Self {
            socket,
            manner,
            gone,
            asked,
            thread: Some(thread),
        }
    }

    /// How it treats every request from now on.
    pub(crate) fn now(&self, manner: Manner) {
        *lock(&self.manner) = manner;
    }
}

impl Drop for EarlierHost {
    fn drop(&mut self) {
        self.gone.store(true, Ordering::Release);
        let _ = UnixStream::connect(&self.socket);
        let _ = self.thread.take().map(std::thread::JoinHandle::join);
        // A child another test has forked keeps a copy of the listener until
        // its exec, and the socket answers until then.
        for _ in 0..100 {
            if nobody_listens(&self.socket) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
    }
}

/// Whether a connect to `socket` is refused, without ever waiting: where nobody
/// accepts and the queue is full, a blocking connect waits on Linux.
fn nobody_listens(socket: &Path) -> bool {
    // SAFETY: all zeroes is a valid `sockaddr_un`.
    let mut addr: libc::sockaddr_un = unsafe { std::mem::zeroed() };
    addr.sun_family = libc::AF_UNIX as libc::sa_family_t;
    let path = socket.as_os_str().as_bytes();
    assert!(path.len() < addr.sun_path.len(), "{}", socket.display());
    for (to, from) in addr.sun_path.iter_mut().zip(path) {
        *to = *from as libc::c_char;
    }
    let probe = crate::procguard::with_inheritance_lock(|| {
        // SAFETY: `socket` has no memory preconditions, and the descriptor it
        // returns is owned by nobody else.
        let probe = unsafe {
            let fd = libc::socket(libc::AF_UNIX, libc::SOCK_STREAM, 0);
            assert!(fd >= 0, "{}", std::io::Error::last_os_error());
            OwnedFd::from_raw_fd(fd)
        };
        // SAFETY: `probe` is open.
        let set = unsafe { libc::fcntl(probe.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) };
        assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
        probe
    });
    // SAFETY: `probe` is open, and `addr` is initialised, ends in a NUL and is
    // as long as stated.
    let connected = unsafe {
        let set = libc::fcntl(probe.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK);
        assert_eq!(set, 0, "{}", std::io::Error::last_os_error());
        libc::connect(
            probe.as_raw_fd(),
            (&addr as *const libc::sockaddr_un).cast(),
            std::mem::size_of::<libc::sockaddr_un>() as libc::socklen_t,
        )
    };
    connected != 0
        && matches!(
            std::io::Error::last_os_error().raw_os_error(),
            Some(libc::ECONNREFUSED | libc::ENOENT)
        )
}

/// macOS refuses a connect to a full queue instead of making it wait.
#[cfg(target_os = "linux")]
#[test]
fn a_full_queue_nobody_accepts_from_does_not_hold_up_the_probe() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("s");
    let listener = crate::procguard::with_inheritance_lock(|| UnixListener::bind(&socket)).unwrap();
    // SAFETY: `listener` is open; this only shortens its queue.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 1) }, 0);
    for _ in 0..10 {
        assert!(!nobody_listens(&socket));
    }
    drop(listener);
    // Another test's child may hold a copy until its exec.
    assert!(crate::test_support::wait_until(
        std::time::Duration::from_secs(30),
        || nobody_listens(&socket)
    ));
}

/// Answers one connection until the app closes it.
fn serve(
    protocol: u32,
    mut stream: UnixStream,
    behaves: &Mutex<Manner>,
    gone: &AtomicBool,
    asked: &AtomicUsize,
) {
    while let Ok(Some((header, _))) = read_frame(&mut stream) {
        let Envelope { id, request } = decode(&header).unwrap();
        asked.fetch_add(1, Ordering::AcqRel);
        let manner = loop {
            let manner = *lock(behaves);
            if manner != Manner::SaysNothing {
                break manner;
            }
            if gone.load(Ordering::Acquire) {
                return;
            }
            std::thread::sleep(HANGING);
        };
        let answer = match (manner, request) {
            (Manner::Refuses, _) => Err("Another Waylode window is connected.".to_owned()),
            (_, Request::Hello { .. }) => Ok(serde_json::json!({
                "protocol": protocol, "build": "0.1.0", "pid": 1, "sessions": 1
            })),
            (Manner::AnswersEnded, Request::List) => Ok(serde_json::json!([])),
            (_, Request::List) => Ok(serde_json::json!([{
                "id": SESSION, "shell": "sh", "cwd": "/", "repo": "/",
                "launcher": "claude", "run_id": RUN,
                "detached": true, "ending": false
            }])),
            _ => Ok(serde_json::Value::Null),
        };
        let (ok, error) = match answer {
            Ok(ok) => (Some(ok), None),
            Err(error) => (None, Some(error)),
        };
        if write_frame(&mut stream, &HostFrame::Reply { id, ok, error }, &[]).is_err() {
            return;
        }
    }
}

/// An app after an update: its ledger has [`SESSION`] as still running.
pub(crate) struct Updated {
    pub(crate) sessions: TerminalSessions,
    ledger: tempfile::TempDir,
}

impl Updated {
    pub(crate) fn new() -> Self {
        let ledger = tempfile::tempdir().unwrap();
        let before = SessionLedger::open(ledger.path().join(SESSION_LEDGER_FILE));
        let repo = ledger.path().to_string_lossy().into_owned();
        before.record_spawn(NewSessionRow {
            terminal_id: SESSION.to_owned(),
            launcher: "claude".to_owned(),
            native_id: Some(CONVERSATION.to_owned()),
            repo_path: repo.clone(),
            start_dir: None,
            cwd: repo,
            mode: None,
            reopen_row_id: None,
            parent_row_id: None,
        });
        drop(before);
        let sessions = TerminalSessions::default();
        crate::local_socket::private_dir(&sessions.host.config().dir).unwrap();
        let sessions = TerminalSessions {
            session_ledger: Arc::new(SessionLedger::open(ledger.path().join(SESSION_LEDGER_FILE))),
            ..sessions
        };
        Self { sessions, ledger }
    }

    pub(crate) fn dir(&self) -> &Path {
        &self.sessions.host.config().dir
    }

    /// Has the app look for earlier hosts in `dir` too.
    pub(crate) fn look_also_in(&self, dir: PathBuf) {
        self.sessions.host.inner.earlier.look_also_in(dir);
    }

    fn view(&self) -> SessionLedgerView {
        self.sessions
            .session_ledger()
            .view_with(|_, _| conversation::Transcript::Found)
    }

    /// The session is shown with `reason` and is not offered for reopening. Only
    /// where nobody could tell may a person reopen it; an agent never.
    fn assert_kept(&self, reason: &str) {
        let view = self.view();
        assert_eq!(view.reopenable_count, 0, "{:?}", view.offers);
        assert_eq!(view.offers.len(), 1);
        let ledger = self.sessions.session_ledger();
        let checked = ledger
            .check_reopen_with(&view.offers[0].row_id, |_, _| {
                conversation::Transcript::Found
            })
            .unwrap();
        for offer in [&view.offers[0], &checked.offer] {
            assert!(!offer.resumable);
            assert_eq!(offer.reason.as_deref(), Some(reason));
            assert_eq!(offer.unverified, reason == UNVERIFIED_HOST_REASON);
        }
        assert_eq!(self.reopen(false), Err(reason));
    }

    /// Whether [`SESSION`] may be started here a second time.
    fn reopen(&self, acknowledged: bool) -> Result<(), &'static str> {
        let resumes = Resumes {
            conversation: CONVERSATION.to_owned(),
            row_id: None,
            acknowledged,
        };
        crate::terminal::refuse_running_elsewhere(&self.sessions, &resumes)
    }

    /// The runs earlier hosts list, and whether there may be others.
    fn runs(&self) -> (Vec<String>, bool) {
        let runs = crate::terminal::earlier_runs(&self.sessions);
        (runs.listed.into_iter().collect(), runs.unknown)
    }

    fn statuses(&self) -> Vec<LegacyStatus> {
        let hosts = self.sessions.host.legacy_hosts();
        hosts.into_iter().map(|host| host.status).collect()
    }
}

/// It answers only after the first look: unknown until then, and then listed
/// without anyone asking for it.
#[test]
fn a_host_that_answers_late_is_unknown_first_and_listed_by_the_next_look() {
    let app = Updated::new();
    let host = EarlierHost::start(app.dir(), Manner::SaysNothing);
    let earlier = &app.sessions.host.inner.earlier;
    let (release, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    earlier.before_each_look(move |_, first| {
        if !first {
            let _ = lock(&gate).recv();
        }
    });
    app.sessions.connect_host().unwrap();
    assert!(
        matches!(app.statuses()[..], [LegacyStatus::Failed { .. }]),
        "{:?}",
        app.statuses()
    );
    let told = app.sessions.host_trouble();
    assert!(
        told.iter()
            .any(|t| t.contains("protocol 5") && t.contains("could not be asked")),
        "{told:?}"
    );
    app.sessions.reconcile_session_ledger();
    app.assert_kept(UNVERIFIED_HOST_REASON);

    host.now(Manner::Answers);
    release.send(()).unwrap();
    assert!(earlier.wait_until_settled(Duration::from_secs(60)));
    assert!(matches!(app.statuses()[..], [LegacyStatus::Listed { .. }]));
    let told = app.sessions.host_trouble();
    assert!(
        !told.iter().any(|t| t.contains("could not be asked")),
        "{told:?}"
    );
    assert!(app.sessions.resettle_session_ledger());
    app.assert_kept(OLDER_HOST_REASON);
    assert_eq!(app.runs(), (vec![RUN.to_owned()], false));
    // It is asked again each time, so an agent that has exited is not kept.
    host.now(Manner::AnswersEnded);
    assert_eq!(app.runs(), (Vec::new(), false));
}

/// A refusal is an answer from a host that is there. Once it is gone, so is the
/// doubt: the session is lost and may be reopened.
#[test]
fn a_host_that_refuses_is_recorded_until_it_is_gone() {
    let app = Updated::new();
    let host = EarlierHost::start(app.dir(), Manner::Refuses);
    app.sessions.connect_host().unwrap();
    assert!(
        matches!(&app.statuses()[..], [LegacyStatus::Refused { reason }] if reason.contains("Another")),
        "{:?}",
        app.statuses()
    );
    app.sessions.reconcile_session_ledger();
    app.assert_kept(UNVERIFIED_HOST_REASON);
    assert_eq!(app.runs(), (Vec::new(), true), "it may hold any");
    assert!(
        !app.sessions.host.tracks_run(RUN),
        "this app's own host does not"
    );

    drop(host);
    assert!(app.sessions.legacy_hosts().is_empty());
    assert!(app.sessions.host_trouble().is_empty());
    app.sessions.resettle_session_ledger();
    assert_eq!(app.view().reopenable_count, 1);
    assert_eq!(app.reopen(false), Ok(()));
    assert_eq!(app.runs(), (Vec::new(), false));
}

/// It takes the connection and never answers. The app's own terminals work, and
/// neither a further look nor a quit turns the session into one to reopen.
#[test]
fn a_host_that_says_nothing_keeps_its_sessions_unverified_through_a_quit() {
    let app = Updated::new();
    let _host = EarlierHost::start(app.dir(), Manner::SaysNothing);
    app.sessions.connect_host().unwrap();
    assert!(matches!(app.statuses()[..], [LegacyStatus::Failed { .. }]));
    assert!(crate::terminal::list_sessions(&app.sessions)
        .unwrap()
        .is_empty());
    app.sessions.reconcile_session_ledger();
    app.assert_kept(UNVERIFIED_HOST_REASON);
    assert!(matches!(
        app.sessions.legacy_hosts()[0].status,
        LegacyStatus::Failed { .. }
    ));

    assert_eq!(app.sessions.session_ledger().mark_app_quit(), 0);
    let next = SessionLedger::open(app.ledger.path().join(SESSION_LEDGER_FILE));
    assert!(next.running_terminal_ids().contains(SESSION));
    // Also when that launch quits before it has settled anything.
    assert_eq!(next.mark_app_quit(), 0);
}

/// The person is asked while the host is silent, and confirms once it answers: the
/// start asks again and is refused. When the session has ended by itself, nobody
/// has to open Sessions first, an agent neither.
#[test]
fn a_host_that_answers_while_the_person_is_asked_is_not_overruled() {
    let app = Updated::new();
    let host = EarlierHost::start(app.dir(), Manner::SaysNothing);
    app.sessions.connect_host().unwrap();
    app.sessions.reconcile_session_ledger();
    app.assert_kept(UNVERIFIED_HOST_REASON);
    assert_eq!(app.reopen(true), Ok(()), "confirmed, and still not known");

    host.now(Manner::Answers);
    assert_eq!(app.reopen(true), Err(OLDER_HOST_REASON));
    host.now(Manner::AnswersEnded);
    assert_eq!(app.reopen(false), Ok(()));
}

/// One host refuses, the look goes on to another that hangs, and the first would
/// answer by now. Whoever waits for that look to end is told what the host says
/// now, not what it said to the look.
#[test]
fn the_end_of_a_look_that_was_under_way_is_not_the_answer() {
    let app = Updated::new();
    // Asked in this order.
    let holds = EarlierHost::start_on(4, app.dir(), Manner::Refuses);
    let hangs = EarlierHost::start_on(EARLIER, app.dir(), Manner::SaysNothing);
    app.sessions.connect_host().unwrap();
    app.sessions.reconcile_session_ledger();

    // The first look, then the next one by itself: it has been refused already.
    let deadline = Instant::now() + Duration::from_secs(20);
    while hangs.asked.load(Ordering::Acquire) < 2 {
        assert!(Instant::now() < deadline, "no second look");
        std::thread::sleep(HANGING);
    }
    holds.now(Manner::Answers);
    std::thread::scope(|scope| {
        let reopening = scope.spawn(|| app.reopen(true));
        std::thread::sleep(UNDER_WAY);
        hangs.now(Manner::AnswersEnded);
        assert_eq!(reopening.join().unwrap(), Err(OLDER_HOST_REASON));
    });
}

/// A host that listed its sessions and has gone silent takes longer to give up on
/// than a window waits. The limit holds, and what is not known by then is unknown.
#[test]
fn asking_again_ends_at_its_limit_with_unknown() {
    let app = Updated::new();
    let host = EarlierHost::start(app.dir(), Manner::Answers);
    app.sessions.connect_host().unwrap();
    assert_eq!(app.runs(), (vec![RUN.to_owned()], false));
    host.now(Manner::SaysNothing);
    let began = Instant::now();
    let runs = crate::terminal::earlier_runs_within(&app.sessions, Duration::from_millis(500));
    assert!(began.elapsed() < CALL_DEADLINE, "{:?}", began.elapsed());
    assert!(runs.unknown);
    assert!(runs.listed.is_empty());
}

/// Nothing listens at the socket a dead host left: nothing is said about it.
#[test]
fn a_dead_socket_file_is_passed_over_and_its_session_is_lost() {
    let app = Updated::new();
    drop(EarlierHost::start(app.dir(), Manner::Refuses));
    let socket = app.dir().join(crate::terminal::host::socket_name(EARLIER));
    assert!(socket.exists());
    app.sessions.connect_host().unwrap();
    assert!(app.statuses().is_empty());
    assert!(app.sessions.host_trouble().is_empty());
    app.sessions.reconcile_session_ledger();
    assert_eq!(app.view().reopenable_count, 1);
}

/// The connection is in use before the earlier hosts were asked. A terminal call
/// does not wait for them; the ledger does, and settles nothing until then.
#[test]
fn the_ledger_waits_for_the_first_look_and_terminals_do_not() {
    let app = Updated::new();
    let _host = EarlierHost::start(app.dir(), Manner::Answers);
    let (looking, began) = mpsc::channel();
    let (release, gate) = mpsc::channel::<()>();
    let gate = Mutex::new(gate);
    let earlier = &app.sessions.host.inner.earlier;
    earlier.before_each_look(move |_, _| {
        let _ = looking.send(());
        let _ = lock(&gate).recv();
    });

    assert!(crate::terminal::list_sessions(&app.sessions)
        .unwrap()
        .is_empty());
    began.recv().unwrap();
    app.sessions.reconcile_session_ledger_within(Duration::ZERO);
    let view = app.view();
    assert!(view.reconcile_pending, "nothing is known yet");
    assert!(view.offers.is_empty(), "{:?}", view.offers);

    release.send(()).unwrap();
    app.sessions.reconcile_session_ledger();
    assert!(!app.view().reconcile_pending);
    app.assert_kept(OLDER_HOST_REASON);
}

/// The connection is lost and opened again while the first look is under way.
/// What that look finds is not the answer for the new connection.
#[test]
fn a_reconnect_during_a_look_is_settled_by_the_look_of_the_new_connection() {
    let app = Updated::new();
    let _host = EarlierHost::start(app.dir(), Manner::Answers);
    let earlier = &app.sessions.host.inner.earlier;
    let (looking, began) = mpsc::channel();
    let (releases, gates): (Vec<_>, Vec<_>) = (0..2)
        .map(|_| {
            let (release, gate) = mpsc::channel::<()>();
            (release, Mutex::new(gate))
        })
        .unzip();
    earlier.before_each_look(move |opened, _| {
        let _ = looking.send(opened);
        if let Some(gate) = usize::try_from(opened - 1).ok().and_then(|n| gates.get(n)) {
            let _ = lock(gate).recv();
        }
    });
    let began = || began.recv_timeout(Duration::from_secs(20)).unwrap();

    crate::terminal::list_sessions(&app.sessions).unwrap();
    assert_eq!(began(), 1);
    let conn = app.sessions.host.inner.current().unwrap();
    app.sessions.host.inner.drop_connection(&conn);
    // The host may still count the lost connection for a moment.
    let deadline = Instant::now() + Duration::from_secs(20);
    while let Err(error) = crate::terminal::list_sessions(&app.sessions) {
        assert!(Instant::now() < deadline, "{error}");
        std::thread::sleep(Duration::from_millis(100));
    }
    assert_eq!(began(), 2);

    releases[0].send(()).unwrap();
    assert!(earlier.wait_for_first_look_of(1, Duration::from_secs(20)));
    app.sessions.reconcile_session_ledger_within(Duration::ZERO);
    assert!(app.view().reconcile_pending, "the second is not done");

    releases[1].send(()).unwrap();
    app.sessions.reconcile_session_ledger();
    assert!(!app.view().reconcile_pending);
    app.assert_kept(OLDER_HOST_REASON);
}

/// A quit ends the sessions of this app's own host, also one carried over from
/// the last launch that the ledger never got to settle; it does not end one that
/// host does not list.
#[test]
fn a_quit_marks_the_sessions_the_own_host_lists() {
    let app = Updated::new();
    let ledger = app.sessions.session_ledger();
    assert!(ledger.reconcile_pending());
    assert_eq!(ledger.mark_app_quit_with(&HashSet::new()), 0);
    let own = HashSet::from([SESSION.to_owned()]);
    assert_eq!(ledger.mark_app_quit_with(&own), 1);
    assert_eq!(app.view().reopenable_count, 1);
}

/// The folder of an earlier version goes the same way, and one that cannot be
/// looked in is not an empty one.
#[test]
fn an_earlier_folder_that_cannot_be_looked_in_is_not_taken_for_empty() {
    let own = tempfile::tempdir().unwrap();
    let base = std::env::temp_dir().canonicalize().unwrap();
    let folder = tempfile::Builder::new()
        .prefix("ph")
        .tempdir_in(base)
        .unwrap();
    let client = HostClient::new(HostConfig {
        dir: own.path().to_path_buf(),
        binary: Some("/nonexistent/waylode-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    let earlier = &client.inner.earlier;

    let host = EarlierHost::start(folder.path(), Manner::Refuses);
    client
        .inner
        .probe_other_protocols_in(PROTOCOL, [folder.path()]);
    let (hosts, unknown) = earlier.hosts_and_unknown();
    assert!(matches!(hosts[0].status, LegacyStatus::Refused { .. }));
    assert!(!unknown);
    drop(host);

    let missing = folder.path().join("missing");
    client.inner.probe_other_protocols_in(PROTOCOL, [&*missing]);
    assert_eq!(earlier.hosts_and_unknown(), (Vec::new(), false));

    // Not a folder at all: no reading it, for any user.
    let unreadable = folder.path().join("file");
    std::fs::write(&unreadable, "").unwrap();
    client
        .inner
        .probe_other_protocols_in(PROTOCOL, [&*unreadable]);
    assert_eq!(earlier.hosts_and_unknown(), (Vec::new(), true));
    let told = client.trouble();
    assert!(told[0].contains("could not look for"), "{told:?}");
}
