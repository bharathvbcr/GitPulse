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
    NewSessionRow, SessionLedger, SessionLedgerView, OLDER_HOST_REASON, SESSION_LEDGER_FILE,
    UNVERIFIED_HOST_REASON,
};
use crate::terminal::TerminalSessions;
use crate::workbench::conversation;
use std::os::unix::net::UnixListener;
use std::path::Path;

const EARLIER: u32 = 5;
const SESSION: &str = "term-earlier";
/// Longer than a first look waits.
const SLOW: Duration = Duration::from_secs(3);

#[derive(Clone, Copy)]
enum Manner {
    Answers,
    /// Answers, the introduction only after [`SLOW`].
    AnswersLate,
    Refuses,
    SaysNothing,
}

/// A host of [`EARLIER`] that runs [`SESSION`], until it is dropped. Its socket
/// file stays, as a host that dies leaves it.
struct EarlierHost {
    socket: PathBuf,
    gone: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl EarlierHost {
    fn start(dir: &Path, manner: Manner) -> Self {
        let socket = dir.join(crate::terminal::host::socket_name(EARLIER));
        let listener = UnixListener::bind(&socket).unwrap();
        let gone = Arc::new(AtomicBool::new(false));
        let leaving = gone.clone();
        let thread = std::thread::spawn(move || {
            for stream in listener.incoming() {
                if leaving.load(Ordering::Acquire) {
                    return;
                }
                let stream = stream.unwrap();
                std::thread::spawn(move || serve(stream, manner));
            }
        });
        Self {
            socket,
            gone,
            thread: Some(thread),
        }
    }
}

impl Drop for EarlierHost {
    fn drop(&mut self) {
        self.gone.store(true, Ordering::Release);
        let _ = UnixStream::connect(&self.socket);
        let _ = self.thread.take().map(std::thread::JoinHandle::join);
    }
}

/// Answers one connection until the app closes it.
fn serve(mut stream: UnixStream, manner: Manner) {
    while let Ok(Some((header, _))) = read_frame(&mut stream) {
        let Envelope { id, request } = decode(&header).unwrap();
        let greeting = matches!(request, Request::Hello { .. });
        let answer = match (manner, request) {
            (Manner::SaysNothing, _) => continue,
            (Manner::Refuses, _) => Err("Another Waylode window is connected.".to_owned()),
            (_, Request::Hello { .. }) => Ok(serde_json::json!({
                "protocol": EARLIER, "build": "0.1.0", "pid": 1, "sessions": 1
            })),
            (_, Request::List) => Ok(serde_json::json!([{
                "id": SESSION, "shell": "sh", "cwd": "/", "repo": "/",
                "launcher": "claude", "run_id": "run-earlier",
                "detached": true, "ending": false
            }])),
            _ => Ok(serde_json::Value::Null),
        };
        if greeting && matches!(manner, Manner::AnswersLate) {
            std::thread::sleep(SLOW);
        }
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
struct Updated {
    sessions: TerminalSessions,
    ledger: tempfile::TempDir,
}

impl Updated {
    fn new() -> Self {
        let ledger = tempfile::tempdir().unwrap();
        let before = SessionLedger::open(ledger.path().join(SESSION_LEDGER_FILE));
        let repo = ledger.path().to_string_lossy().into_owned();
        before.record_spawn(NewSessionRow {
            terminal_id: SESSION.to_owned(),
            launcher: "claude".to_owned(),
            native_id: Some("11111111-2222-4333-8444-555555555555".to_owned()),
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

    fn dir(&self) -> &Path {
        &self.sessions.host.config().dir
    }

    fn view(&self) -> SessionLedgerView {
        self.sessions
            .session_ledger()
            .view_with(|_, _| conversation::Transcript::Found)
    }

    /// The session is shown with `reason` and is not offered for reopening.
    fn assert_kept(&self, reason: &str) {
        let view = self.view();
        assert_eq!(view.reopenable_count, 0, "{:?}", view.offers);
        assert_eq!(view.offers.len(), 1);
        assert_eq!(view.offers[0].reason.as_deref(), Some(reason));
    }

    fn statuses(&self) -> Vec<LegacyStatus> {
        let hosts = self.sessions.host.legacy_hosts();
        hosts.into_iter().map(|host| host.status).collect()
    }
}

/// It answers after the first wait is over: unknown until then, and then listed
/// without anyone asking for it.
#[test]
fn a_host_that_answers_late_is_unknown_first_and_listed_by_the_next_look() {
    let app = Updated::new();
    const { assert!(SLOW.as_secs() > PROBE_DEADLINE.as_secs()) };
    let _host = EarlierHost::start(app.dir(), Manner::AnswersLate);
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

    let earlier = &app.sessions.host.inner.earlier;
    assert!(earlier.wait_until_settled(Duration::from_secs(60)));
    assert!(matches!(app.statuses()[..], [LegacyStatus::Listed { .. }]));
    let told = app.sessions.host_trouble();
    assert!(
        !told.iter().any(|t| t.contains("could not be asked")),
        "{told:?}"
    );
    assert!(app.sessions.resettle_session_ledger());
    app.assert_kept(OLDER_HOST_REASON);
    assert!(app.sessions.host.tracks_run("run-earlier"));
    assert!(!app.sessions.host.tracks_run("run-other"));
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
    assert!(app.sessions.host.tracks_run("run-other"), "it may hold any");

    drop(host);
    assert!(app.sessions.legacy_hosts().is_empty());
    assert!(app.sessions.host_trouble().is_empty());
    app.sessions.resettle_session_ledger();
    assert_eq!(app.view().reopenable_count, 1);
    assert!(!app.sessions.host.tracks_run("run-other"));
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
    let earlier = &app.sessions.host.inner.earlier;
    earlier.hold_first_look(move || {
        looking.send(()).unwrap();
        let _ = gate.recv();
    });

    assert!(crate::terminal::list_sessions(&app.sessions)
        .unwrap()
        .is_empty());
    began.recv().unwrap();
    app.sessions.reconcile_session_ledger_within(Duration::ZERO);
    let view = app.view();
    assert!(view.reconcile_pending, "nothing is known yet");
    assert!(view.offers.is_empty(), "{:?}", view.offers);
    assert!(app.sessions.host.tracks_run("run-other"), "nor of any run");

    release.send(()).unwrap();
    app.sessions.reconcile_session_ledger();
    assert!(!app.view().reconcile_pending);
    app.assert_kept(OLDER_HOST_REASON);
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
