//! `Host::knows` against a terminal host that is hung, not yet adopted, or
//! has reported an exit. The host here is a fake on a real socket: the real
//! `server::serve` answers too promptly to be hung on demand.
//!
//! `knows` runs on a bridge worker that holds an intake slot, so it must never
//! wait on the host: a hung host would fill every slot and refuse every report.

use super::*;
use crate::terminal::host::proto::{decode, read_frame, write_frame};
use crate::terminal::{TerminalExitPayload, TerminalSessions};
use std::os::unix::net::UnixListener;
use std::sync::atomic::AtomicBool;
use tauri::Manager as _;

/// What a caller on a bridge worker can afford. The old path took about 10 s.
const PROMPT: Duration = Duration::from_secs(2);

type Writer = Arc<Mutex<UnixStream>>;

/// A terminal host that holds one live session, `term-live`, and can stop
/// answering on demand.
struct FakeHost {
    dir: tempfile::TempDir,
    /// Connections accepted.
    accepts: Arc<AtomicUsize>,
    /// Requests received, other than the fire-and-forget `Limit`, `Stall` and
    /// `Forget` that the app sends without waiting for an answer.
    calls: Arc<AtomicUsize>,
    hung: Arc<AtomicBool>,
    /// How many of the next lists are answered with something that is not one.
    garbage_lists: Arc<AtomicUsize>,
    /// The sessions a list names.
    listed: Arc<Mutex<Vec<String>>>,
    stop: Arc<AtomicBool>,
    writers: Arc<Mutex<Vec<Writer>>>,
}

impl FakeHost {
    fn start() -> Self {
        Self::start_on(PROTOCOL)
    }

    /// A fake host of `protocol`: its socket is named for it and its hello
    /// says it. The frames it answers are the subset every protocol shares
    /// (`compat_v4`), so it stands in for an older host as well as this one.
    fn start_on(protocol: u32) -> Self {
        // A socket path has a short limit: the system temp directory, not a
        // long scratch one.
        let dir = tempfile::Builder::new()
            .prefix("ph")
            .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
            .unwrap();
        let listener = UnixListener::bind(
            dir.path()
                .join(crate::terminal::host::socket_name(protocol)),
        )
        .unwrap();
        listener.set_nonblocking(true).unwrap();
        let fake = Self {
            dir,
            accepts: Arc::default(),
            calls: Arc::default(),
            hung: Arc::default(),
            garbage_lists: Arc::default(),
            listed: Arc::new(Mutex::new(vec!["term-live".to_owned()])),
            stop: Arc::default(),
            writers: Arc::default(),
        };
        let (accepts, calls, hung, garbage, listed, stop, writers) = (
            fake.accepts.clone(),
            fake.calls.clone(),
            fake.hung.clone(),
            fake.garbage_lists.clone(),
            fake.listed.clone(),
            fake.stop.clone(),
            fake.writers.clone(),
        );
        std::thread::spawn(move || {
            while !stop.load(Ordering::Acquire) {
                let Ok((stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                stream.set_nonblocking(false).unwrap();
                accepts.fetch_add(1, Ordering::AcqRel);
                let writer: Writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
                writers.lock().unwrap().push(writer.clone());
                let (calls, hung, garbage, listed) =
                    (calls.clone(), hung.clone(), garbage.clone(), listed.clone());
                std::thread::spawn(move || {
                    serve(protocol, stream, writer, &calls, &hung, &garbage, &listed)
                });
            }
        });
        fake
    }

    fn config(&self) -> HostConfig {
        HostConfig {
            dir: self.dir.path().to_path_buf(),
            binary: Some("/nonexistent/gitpulse-ptyd".into()),
            idle_exit: None,
            log_dir: None,
        }
    }

    /// From here on every request is read, counted and left unanswered.
    fn hang(&self) {
        self.hung.store(true, Ordering::Release);
    }

    fn accepts(&self) -> usize {
        self.accepts.load(Ordering::Acquire)
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::Acquire)
    }

    /// The host reports that `session` ended.
    fn end(&self, session: &str) {
        let frame = HostFrame::Exit {
            ended: WireEnded {
                payload: TerminalExitPayload {
                    id: session.to_owned(),
                    exit_code: Some(0),
                    signal: String::new(),
                    error: None,
                    reaped: true,
                    ended_by_gitpulse: false,
                },
                ended_by_gitpulse: false,
                program: "sh".into(),
                cwd: "/".into(),
                run_id: None,
            },
        };
        for writer in self.writers.lock().unwrap().iter() {
            write_frame(&mut *writer.lock().unwrap(), &frame, &[]).unwrap();
        }
    }
}

impl Drop for FakeHost {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        for writer in self.writers.lock().unwrap().iter() {
            let _ = writer.lock().unwrap().shutdown(std::net::Shutdown::Both);
        }
    }
}

fn serve(
    protocol: u32,
    stream: UnixStream,
    writer: Writer,
    calls: &AtomicUsize,
    hung: &AtomicBool,
    garbage: &AtomicUsize,
    listed: &Mutex<Vec<String>>,
) {
    let mut input = BufReader::new(stream);
    while let Ok(Some((header, _))) = read_frame(&mut input) {
        let Ok(Envelope { id, request }) = decode::<Envelope>(&header) else {
            return;
        };
        let ok = match request {
            Request::Limit { .. } | Request::Stall { .. } | Request::Forget { .. } => continue,
            Request::Hello { .. } => {
                calls.fetch_add(1, Ordering::AcqRel);
                serde_json::to_value(Hello {
                    protocol,
                    build: crate::updates::CURRENT_VERSION.to_owned(),
                    pid: std::process::id(),
                    sessions: 1,
                    negotiated_protocol: None,
                    granted_capabilities: None,
                })
            }
            Request::List => {
                calls.fetch_add(1, Ordering::AcqRel);
                if garbage
                    .try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1))
                    .is_ok()
                {
                    serde_json::to_value("not a list of sessions")
                } else {
                    let sessions: Vec<TerminalListing> = listed
                        .lock()
                        .unwrap()
                        .iter()
                        .map(|id| TerminalListing {
                            id: id.clone(),
                            shell: "sh".into(),
                            cwd: "/".into(),
                            repo: "/".into(),
                            launcher: None,
                            run_id: None,
                            detached: false,
                            ending: false,
                            parent_session_id: None,
                            title: None,
                            name: None,
                            quiet_ms: None,
                            protected: false,
                            runner: None,
                            runner_session_id: None,
                            isolation: None,
                        })
                        .collect();
                    serde_json::to_value(sessions)
                }
            }
            Request::Receipts => {
                calls.fetch_add(1, Ordering::AcqRel);
                serde_json::to_value(Vec::<WireEnded>::new())
            }
            Request::Transcript { .. } => {
                calls.fetch_add(1, Ordering::AcqRel);
                serde_json::to_value(crate::terminal::TranscriptRead::Found(
                    crate::terminal::TranscriptTail {
                        data_b64: "aGk=".into(),
                        bytes: 2,
                        retained: 2,
                        total_bytes: 2,
                        truncated: false,
                        rotated: false,
                        clipped: false,
                        gap_markers: 0,
                        unrecorded_bytes: 0,
                        redacted: false,
                        live: true,
                        settled: true,
                        recording_error: None,
                        run_id: None,
                    },
                ))
            }
            _ => {
                calls.fetch_add(1, Ordering::AcqRel);
                Ok(serde_json::Value::Null)
            }
        }
        .unwrap();
        if hung.load(Ordering::Acquire) {
            continue;
        }
        let reply = HostFrame::Reply {
            id,
            ok: Some(ok),
            error: None,
        };
        if write_frame(&mut *writer.lock().unwrap(), &reply, &[]).is_err() {
            return;
        }
    }
}

/// The app's registry against `fake`, with `knows` asked as the bridge asks it.
struct Fixture {
    sessions: TerminalSessions,
    host: Arc<dyn crate::alerts::Host>,
    _app: tauri::App<tauri::test::MockRuntime>,
}

fn fixture(fake: &FakeHost) -> Fixture {
    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    let sessions = TerminalSessions::with_host(fake.config());
    sessions.bind_app(app.handle());
    app.manage(sessions.clone());
    let host = crate::workbench::notifications::session_host(app.handle());
    Fixture {
        sessions,
        host,
        _app: app,
    }
}

fn timed(host: &Arc<dyn crate::alerts::Host>, key: &str) -> (bool, Duration) {
    let started = Instant::now();
    let known = host.knows(key);
    (known, started.elapsed())
}

/// AC: a hung terminal host cannot hold the check. After adoption the answer
/// comes from what this app already holds, with no request to the host: the
/// live session is known, a stranger is not, and neither waits.
#[test]
fn a_hung_host_does_not_hold_the_session_check() {
    let fake = FakeHost::start();
    let app = fixture(&fake);
    app.sessions.connect_host().unwrap();
    fake.hang();
    let before = fake.calls();

    let (live, took) = timed(&app.host, "term-live");
    assert!(live, "a session the host listed is known");
    assert!(took < PROMPT, "the check waited {took:?} on a hung host");
    let (stranger, took) = timed(&app.host, "term-404");
    assert!(!stranger, "a session the host never listed is not known");
    assert!(took < PROMPT, "the check waited {took:?} on a hung host");
    assert_eq!(
        fake.calls(),
        before,
        "the check sent the host a request it would never answer"
    );
}

/// AC: a check never connects. Before the app has read the host's sessions it
/// cannot tell, which is refused, and it does not start or reach a host to
/// find out: that is for the app's own start-up, not for a hook report.
#[test]
fn the_check_before_adoption_refuses_and_does_not_connect() {
    let fake = FakeHost::start();
    let app = fixture(&fake);

    let (known, took) = timed(&app.host, "term-live");
    assert!(!known, "a registry that was never asked cannot vouch");
    assert!(took < PROMPT, "the check took {took:?}");
    assert_eq!(fake.accepts(), 0, "the check connected to the host");
}

/// A session whose exit was recorded is no longer known, and the check still
/// asks nothing of the host.
#[test]
fn a_session_that_exited_is_no_longer_known() {
    let fake = FakeHost::start();
    let app = fixture(&fake);
    app.sessions.connect_host().unwrap();
    assert!(app.host.knows("term-live"));
    let before = fake.calls();

    fake.end("term-live");
    let held = || app.sessions.host.known_sessions();
    let deadline = Instant::now() + Duration::from_secs(10);
    while held() > 0 {
        assert!(Instant::now() < deadline, "the exit was never recorded");
        std::thread::sleep(Duration::from_millis(10));
    }

    let (known, took) = timed(&app.host, "term-live");
    assert!(!known, "an ended session is not known");
    assert!(took < PROMPT, "the check took {took:?}");
    assert_eq!(fake.calls(), before);
}

/// A listing that fails is tried again without anyone asking: until it
/// succeeds the check refuses, and it must not stay refusing for the life of a
/// connection that nothing re-lists on.
#[test]
fn a_failed_first_listing_is_retried_in_the_background() {
    let fake = FakeHost::start();
    fake.garbage_lists.store(1, Ordering::Release);
    let app = fixture(&fake);
    assert!(app.sessions.connect_host().is_err());
    assert!(!app.host.knows("term-live"), "nothing has been listed");

    let deadline = Instant::now() + Duration::from_secs(10);
    while !app.host.knows("term-live") {
        assert!(Instant::now() < deadline, "the listing was never retried");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(fake.accepts(), 2, "one failed connection, one retry");
}

#[test]
fn an_adopted_session_the_ledger_records_as_a_runner_is_a_runner_tab() {
    use crate::terminal::session_ledger::NewSessionRow;
    let (runner_id, local_id) = ("term-adopted-runner", "term-adopted-local");
    let fake = FakeHost::start();
    *fake.listed.lock().unwrap() = vec![runner_id.to_owned(), local_id.to_owned()];
    let app = fixture(&fake);
    let row = |id: &str, runner: Option<&str>| NewSessionRow {
        terminal_id: id.to_owned(),
        launcher: "claude".to_owned(),
        native_id: None,
        repo_path: "/".to_owned(),
        start_dir: None,
        cwd: "/".to_owned(),
        mode: Some("ask".to_owned()),
        reopen_row_id: None,
        runner: runner.map(str::to_owned),
        runner_session_id: None,
        parent_row_id: None,
    };
    app.sessions
        .session_ledger()
        .record_spawn(row(runner_id, Some("mini")));
    app.sessions
        .session_ledger()
        .record_spawn(row(local_id, None));
    assert!(
        !crate::terminal::is_runner_tab(runner_id),
        "this process has opened no runner tab: its own list is empty"
    );

    app.sessions.connect_host().unwrap();

    assert!(crate::terminal::is_runner_tab(runner_id));
    assert!(!crate::terminal::is_runner_tab(local_id));
    let notice = |key: &str| crate::alerts::Notice {
        key: key.to_owned(),
        origin: crate::alerts::Origin::Terminal,
        label: "Claude Code".into(),
        place: None,
        event: Some("agent_needs_input"),
        detail: Some("approve the migration".into()),
        is_agent: true,
        channel: "osc7501",
        subject: None,
        subagent: false,
        agent_id: None,
        fully_idle: None,
        provider_session_id: None,
    };
    assert_eq!(
        crate::alerts::try_offer(notice(runner_id)),
        crate::alerts::Offer::UnknownSession,
        "an adopted runner tab's notice is refused"
    );
    assert_ne!(
        crate::alerts::try_offer(notice(local_id)),
        crate::alerts::Offer::UnknownSession,
        "a local session's is not"
    );
    let listed = crate::terminal::list_sessions(&app.sessions).unwrap();
    let runner_of = |id: &str| listed.iter().find(|l| l.id == id).unwrap().runner.clone();
    assert_eq!(runner_of(runner_id).as_deref(), Some("mini"));
    assert_eq!(runner_of(local_id), None);
}

/// An unconnected host client holds no session list and vouches for nothing,
/// without dialing or spawning the host on a hot check.
#[test]
fn an_unconnected_host_registry_vouches_for_nothing_until_it_lists() {
    let fake = FakeHost::start();
    let app = fixture(&fake);
    assert!(!app.host.knows("term-live"));
    assert!(!app.host.knows(""));
    assert_eq!(fake.accepts(), 0);
}

/// A connection that was marked closed by a failed write is not yet known to
/// have been lost: its reader has not returned, so `lost` has not run. A
/// connect in that gap stores a new connection; the old listing must not be
/// vouched for on it, and a connection whose own listing fails must not be kept.
#[test]
fn a_new_connection_does_not_inherit_the_old_listing_when_its_own_fails() {
    let fake = FakeHost::start();
    let app = fixture(&fake);
    app.sessions.connect_host().unwrap();
    assert!(app.host.knows("term-live"));
    let client = app.sessions.host.clone();

    // Closed as a failed write closes it: no shutdown, so the reader never wakes.
    client
        .inner
        .current()
        .unwrap()
        .closed
        .store(true, Ordering::Release);
    fake.garbage_lists.store(1, Ordering::Release);
    assert!(
        client.connect().is_err(),
        "the second listing is unreadable"
    );

    assert!(
        !app.host.knows("term-live"),
        "a connection that never listed vouched for an earlier connection's sessions"
    );
}

/// Exit frames that have been delivered leave their sessions unknown at once,
/// whether or not the thread that records each has started. (Before the fix the
/// check raced those threads, so this failed only some of the time.)
#[test]
fn delivered_exits_are_not_vouched_for_while_their_recording_is_pending() {
    let fake = FakeHost::start();
    let ids: Vec<String> = (0..60).map(|n| format!("term-9-{n:x}")).collect();
    *fake.listed.lock().unwrap() = ids.clone();
    let app = fixture(&fake);
    app.sessions.connect_host().unwrap();
    let client = app.sessions.host.clone();
    let conn = client.inner.current().unwrap();
    let before = conn.delivered();

    for id in &ids {
        fake.end(id);
    }
    let deadline = Instant::now() + Duration::from_secs(10);
    while conn.delivered() < before + ids.len() as u64 {
        assert!(Instant::now() < deadline, "the exits were not delivered");
        std::thread::sleep(Duration::from_millis(1));
    }

    let still: Vec<&String> = ids.iter().filter(|id| app.host.knows(id)).collect();
    assert!(
        still.is_empty(),
        "{} delivered exits were still vouched for",
        still.len()
    );
}

/// `knows` against the old way, a `List` to a host that answers at once, in a
/// release build: `cargo test --release --lib -- --ignored --nocapture
/// terminal::host::client::tests::timing`. The old path is the body `knows`
/// had at fa89a7e6. Numbers are for this fake host and this machine only.
#[test]
#[ignore = "a measurement: run in release mode with --ignored --nocapture"]
fn timing_knows_against_the_list_it_replaced() {
    let fake = FakeHost::start();
    let app = fixture(&fake);
    app.sessions.connect_host().unwrap();
    let n = 200;
    let (mut old, mut new) = (Vec::with_capacity(n), Vec::with_capacity(n));
    for _ in 0..n {
        let started = Instant::now();
        let held = crate::terminal::list_sessions(&app.sessions)
            .map(|listed| listed.iter().any(|session| session.id == "term-live"));
        old.push(started.elapsed());
        assert_eq!(held, Ok(true));
        let started = Instant::now();
        assert!(app.host.knows("term-live"));
        new.push(started.elapsed());
    }
    for (name, mut samples) in [("old list_sessions", old), ("new knows", new)] {
        samples.sort();
        eprintln!(
            "TIMING {name}: n={} min={:?} median={:?} max={:?}",
            samples.len(),
            samples[0],
            samples[samples.len() / 2],
            samples[samples.len() - 1]
        );
    }
}

/// When the app cannot resolve a host socket directory, `HostClient::unavailable`
/// fails closed with the configuration reason and surfaces it in `trouble()`.
#[test]
fn unavailable_host_client_fails_closed_and_reports_reason() {
    let client = HostClient::unavailable(
        "The terminal host has no directory: missing AppData".to_owned(),
        Default::default(),
        Default::default(),
    );
    assert_eq!(
        client.trouble(),
        vec!["The terminal host has no directory: missing AppData".to_owned()]
    );
    let err = client.connect().unwrap_err();
    assert!(
        err.contains("missing AppData"),
        "expected unavailable reason in connect error, got: {err}"
    );
}

/// Detach and shutdown on a cold host client (no live connection and no socket
/// file on disk) return cleanly without trying to start or spawn a host.
#[test]
fn cold_detach_and_shutdown_do_not_spawn_host_when_socket_absent() {
    let dir = tempfile::Builder::new()
        .prefix("ph")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let starts = Arc::new(AtomicUsize::new(0));
    let starts_seen = starts.clone();
    let client = HostClient::for_unit_test_with_shared_state(
        HostConfig {
            dir: dir.path().to_path_buf(),
            binary: None,
            idle_exit: None,
            log_dir: None,
        },
        Default::default(),
        Default::default(),
        move |_| {
            starts_seen.fetch_add(1, Ordering::AcqRel);
            Err("starter must not be called when host is cold".to_owned())
        },
    );
    assert_eq!(client.detach_all(), Ok(0));
    assert_eq!(client.stop_all(), Ok(()));
    assert_eq!(starts.load(Ordering::Acquire), 0);
}

#[test]
fn failed_host_start_records_trouble_for_every_launch_error() {
    let dir = tempfile::Builder::new()
        .prefix("ph")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let client = HostClient::new(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some("/nonexistent/gitpulse-ptyd".into()),
        idle_exit: None,
        log_dir: None,
    });
    let err = client.connect().unwrap_err();
    assert!(
        err.contains("/nonexistent/gitpulse-ptyd"),
        "expected missing binary path in connect error, got: {err}"
    );
    let trouble = client.trouble();
    assert!(
        !trouble.is_empty()
            && trouble
                .iter()
                .any(|t| t.contains("/nonexistent/gitpulse-ptyd")),
        "expected trouble to record missing binary launch failure, got: {trouble:?}"
    );
}

#[test]
fn rapid_disconnect_and_relaunch_never_refuses_successor_as_duplicate_window() {
    let sessions = TerminalSessions::default();
    let config = sessions.host.config().clone();
    sessions.connect_host().unwrap();
    sessions.disconnect_host();
    for round in 0..25 {
        let next = HostClient::new(config.clone());
        next.connect()
            .unwrap_or_else(|e| panic!("round {round}: {e}"));
        next.disconnect();
    }
}

/// A protocol bump must not orphan the sessions of the host it leaves behind:
/// an app of a later protocol that finds a host with sessions records them,
/// can list, read and stop them, and a probe that finds nothing clears the
/// record. The host is a protocol-4 host left running across the update; the
/// app is this build.
#[test]
fn a_probe_from_a_later_protocol_records_what_the_older_host_still_holds() {
    use crate::terminal::host::legacy::{LegacyError, LegacyStatus};
    const { assert!(PROTOCOL > 4, "this build is the later protocol") };
    let fake = FakeHost::start_on(4);
    let client = HostClient::new(fake.config());
    assert!(
        client.legacy_hosts().is_empty(),
        "nothing is known before a probe"
    );

    client.inner.probe_other_protocols_for(PROTOCOL);
    let hosts = client.legacy_hosts();
    assert_eq!(hosts.len(), 1, "{hosts:?}");
    assert_eq!(hosts[0].protocol, 4);
    let LegacyStatus::Listed { info, sessions } = &hosts[0].status else {
        panic!("not listed: {:?}", hosts[0].status);
    };
    assert_eq!(info.sessions, 1);
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, "term-live");
    assert!(
        client
            .trouble()
            .iter()
            .any(|t| t.contains(&format!("speaks protocol {PROTOCOL}"))
                && t.contains("1 session(s)")),
        "the skew is still reported: {:?}",
        client.trouble()
    );

    // The skew message no longer says they cannot be shown: they are listed.
    assert!(
        client
            .trouble()
            .iter()
            .any(|t| t.contains("listed under Sessions") && !t.contains("cannot show them")),
        "{:?}",
        client.trouble()
    );
    // Asked again, the record is the same host with the same session.
    let rescanned = client.legacy_rescan();
    assert_eq!(rescanned.len(), 1);
    assert!(matches!(
        &rescanned[0].status,
        LegacyStatus::Listed { sessions, .. } if sessions.len() == 1
    ));

    client.legacy_kill(4, "term-live").unwrap();
    assert!(matches!(
        client.legacy_kill(3, "term-live"),
        Err(LegacyError::NoCompat(3))
    ));

    // Once the app speaks this host's own protocol it is not another host,
    // and the earlier record is replaced by the empty one.
    client.inner.probe_other_protocols_for(4);
    assert!(client.legacy_hosts().is_empty());
}

#[test]
fn probing_also_discovers_and_controls_legacy_ptyd_in_legacy_dir() {
    use crate::terminal::host::legacy::LegacyStatus;
    const { assert!(PROTOCOL > 4, "this build is the later protocol") };
    let primary_dir = tempfile::Builder::new()
        .prefix("ph-primary")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let fake_legacy = FakeHost::start_on(4);
    let client = HostClient::new(HostConfig {
        dir: primary_dir.path().to_path_buf(),
        binary: None,
        idle_exit: None,
        log_dir: None,
    });

    client
        .inner
        .probe_other_protocols_in(PROTOCOL, Some(fake_legacy.dir.path()));
    let hosts = client.legacy_hosts();
    assert_eq!(hosts.len(), 1, "{hosts:?}");
    assert_eq!(
        hosts[0].socket,
        fake_legacy
            .dir
            .path()
            .join(crate::terminal::host::socket_name(4))
    );
    assert!(matches!(
        &hosts[0].status,
        LegacyStatus::Listed { sessions, .. } if sessions.len() == 1 && sessions[0].id == "term-live"
    ));

    let rescanned = client.legacy_rescan();
    assert_eq!(rescanned.len(), 1);
    assert!(matches!(
        &rescanned[0].status,
        LegacyStatus::Listed { sessions, .. } if sessions.len() == 1
    ));

    client.legacy_kill(4, "term-live").unwrap();
}

#[test]
fn probing_recovers_and_controls_protocol_5_gitpulse_ptyd_in_legacy_dir() {
    use crate::terminal::host::legacy::LegacyStatus;
    let primary_dir = tempfile::Builder::new()
        .prefix("ph-primary5")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    // A pre-rename `gitpulse-ptyd` speaks protocol 5, which this build (6)
    // reaches through the legacy dialect it shares with v4.
    const GITPULSE_PTYD_PROTOCOL: u32 = 5;
    const { assert!(PROTOCOL != GITPULSE_PTYD_PROTOCOL) };
    let fake_legacy = FakeHost::start_on(GITPULSE_PTYD_PROTOCOL);
    let client = HostClient::new(HostConfig {
        dir: primary_dir.path().to_path_buf(),
        binary: None,
        idle_exit: None,
        log_dir: None,
    });

    client
        .inner
        .probe_other_protocols_in(PROTOCOL, Some(fake_legacy.dir.path()));
    let hosts = client.legacy_hosts();
    assert_eq!(hosts.len(), 1, "{hosts:?}");
    assert_eq!(hosts[0].protocol, GITPULSE_PTYD_PROTOCOL);
    assert!(matches!(
        &hosts[0].status,
        LegacyStatus::Listed { sessions, .. } if sessions.len() == 1 && sessions[0].id == "term-live"
    ));

    let transcript = client
        .legacy_transcript(GITPULSE_PTYD_PROTOCOL, "term-live", 1024, true)
        .unwrap();
    assert!(matches!(
        transcript,
        crate::terminal::TranscriptRead::Found(tail) if tail.data_b64 == "aGk="
    ));
    client
        .legacy_kill(GITPULSE_PTYD_PROTOCOL, "term-live")
        .unwrap();
}

#[test]
fn legacy_kill_and_transcript_fall_through_when_two_dirs_share_a_protocol() {
    use crate::terminal::host::compat_v4::{read_frame, write_frame, HostFrame};
    use crate::terminal::host::legacy::LegacyStatus;

    let first = FakeHost::start_on(4);
    // Replace first's v4 socket with a host holding a different session that
    // rejects `term-live` with "no such session", so the client must fall
    // through to `second` instead of being shadowed by `first`.
    drop(first);
    let dir1 = tempfile::Builder::new()
        .prefix("ph-d1")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let dir2 = FakeHost::start_on(4);
    let listener1 =
        UnixListener::bind(dir1.path().join(crate::terminal::host::socket_name(4))).unwrap();
    listener1.set_nonblocking(true).unwrap();
    let stop1 = Arc::new(AtomicBool::new(false));
    let stop1_bg = stop1.clone();
    std::thread::spawn(move || {
        while !stop1_bg.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener1.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let stop_conn = stop1_bg.clone();
            std::thread::spawn(move || {
                while !stop_conn.load(Ordering::Acquire) {
                    let Ok(Some((header, _))) = read_frame(&mut stream) else {
                        return;
                    };
                    let header: serde_json::Value = serde_json::from_slice(&header).unwrap();
                    let id = header["id"].as_u64().unwrap();
                    let frame = match header["op"].as_str().unwrap() {
                        "hello" => HostFrame::Reply {
                            id,
                            ok: Some(serde_json::json!({
                                "protocol": 4,
                                "build": "0.1.0",
                                "pid": 111,
                                "sessions": 1
                            })),
                            error: None,
                        },
                        "list" => HostFrame::Reply {
                            id,
                            ok: Some(serde_json::json!([])),
                            error: None,
                        },
                        _ => HostFrame::Reply {
                            id,
                            ok: None,
                            error: Some("no such session".into()),
                        },
                    };
                    if write_frame(&mut stream, &frame, &[]).is_err() {
                        return;
                    }
                }
            });
        }
    });

    let client = HostClient::new(HostConfig {
        dir: dir1.path().to_path_buf(),
        binary: None,
        idle_exit: None,
        log_dir: None,
    });
    // Seed both reports directly via `probe_other_protocols_in`.
    client
        .inner
        .probe_other_protocols_in(PROTOCOL, Some(dir2.dir.path()));
    let hosts = client.legacy_hosts();
    assert_eq!(hosts.len(), 2, "{hosts:?}");
    assert!(hosts
        .iter()
        .all(|h| h.protocol == 4 && matches!(h.status, LegacyStatus::Listed { .. })));

    let transcript = client
        .legacy_transcript(4, "term-live", 1024, true)
        .unwrap();
    assert!(matches!(
        transcript,
        crate::terminal::TranscriptRead::Found(_)
    ));
    client.legacy_kill(4, "term-live").unwrap();
    stop1.store(true, Ordering::Release);
}

#[test]
fn legacy_gitpulse_dir_probe_uses_socket_protocol_for_protocol_4_host() {
    use crate::terminal::host::legacy::LegacyStatus;

    let legacy_dir = tempfile::Builder::new()
        .prefix("lg")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let sock_path = legacy_dir
        .path()
        .join(crate::terminal::host::socket_name(4));
    let listener = UnixListener::bind(&sock_path).unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let saw_wrong_protocol = Arc::new(AtomicBool::new(false));
    let stop_srv = stop.clone();
    let wrong_srv = saw_wrong_protocol.clone();

    let server = std::thread::spawn(move || {
        while !stop_srv.load(Ordering::Acquire) {
            let Ok((mut stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(5));
                continue;
            };
            let _ = stream.set_nonblocking(false);
            let mut reader = std::io::BufReader::new(stream.try_clone().unwrap());
            while let Ok(Some((header, _))) = read_frame(&mut reader) {
                let Ok(Envelope { id, request }) = decode::<Envelope>(&header) else {
                    break;
                };
                match request {
                    Request::Hello { protocol, .. } => {
                        if protocol != 4 {
                            wrong_srv.store(true, Ordering::Release);
                            let reply = HostFrame::Reply {
                                id,
                                ok: None,
                                error: Some(format!(
                                    "protocol mismatch: expected 4, got {protocol}"
                                )),
                            };
                            let _ = write_frame(&mut stream, &reply, &[]);
                            break;
                        }
                        let reply = HostFrame::Reply {
                            id,
                            ok: Some(
                                serde_json::to_value(Hello {
                                    protocol: 4,
                                    build: "0.1.9-legacy".to_owned(),
                                    pid: std::process::id(),
                                    sessions: 1,
                                    negotiated_protocol: None,
                                    granted_capabilities: None,
                                })
                                .unwrap(),
                            ),
                            error: None,
                        };
                        let _ = write_frame(&mut stream, &reply, &[]);
                    }
                    Request::List => {
                        let reply = HostFrame::Reply {
                            id,
                            ok: Some(
                                serde_json::to_value(vec![TerminalListing {
                                    id: "legacy-v4-term".to_owned(),
                                    shell: "/bin/zsh".to_owned(),
                                    cwd: "/tmp".to_owned(),
                                    repo: "/tmp".to_owned(),
                                    launcher: None,
                                    run_id: None,
                                    detached: false,
                                    ending: false,
                                    parent_session_id: None,
                                    title: None,
                                    name: None,
                                    quiet_ms: None,
                                    protected: false,
                                    runner: None,
                                    runner_session_id: None,
                                    isolation: None,
                                }])
                                .unwrap(),
                            ),
                            error: None,
                        };
                        let _ = write_frame(&mut stream, &reply, &[]);
                    }
                    _ => break,
                }
            }
        }
    });

    let own_dir = tempfile::Builder::new()
        .prefix("wn")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let cfg = HostConfig {
        dir: own_dir.path().to_path_buf(),
        binary: Some(PathBuf::from("/nonexistent/waylode-ptyd")),
        idle_exit: None,
        log_dir: None,
    };
    let client = HostClient::new(cfg);
    let mut reports = Vec::new();
    client
        .inner
        .probe_legacy_dir_for(legacy_dir.path(), PROTOCOL, &mut reports);

    stop.store(true, Ordering::Release);
    let _ = server.join();

    assert!(
        !saw_wrong_protocol.load(Ordering::Acquire),
        "probe_legacy_dir_for must send socket protocol 4, not current PROTOCOL"
    );
    assert_eq!(reports.len(), 1, "{reports:?}");
    assert_eq!(reports[0].protocol, 4);
    let LegacyStatus::Listed { sessions, .. } = &reports[0].status else {
        panic!("expected Listed status, got {:?}", reports[0].status);
    };
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].id, "legacy-v4-term");
}

/// A host that was granted a `Retire` between this app's accept and its hello
/// answers the hello with a refusal and exits. That is not this app being
/// refused: the connection waits for the old host to be gone, starts a fresh
/// one and introduces itself there, and records no trouble on the way.
#[test]
fn a_hello_answered_as_retiring_waits_for_the_host_to_go_and_starts_another() {
    let dir = tempfile::Builder::new()
        .prefix("ph")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir
        .path()
        .join(crate::terminal::host::socket_name(PROTOCOL));

    // The dying host: it takes one connection, refuses its hello as a retiring
    // host does, then lets go of its socket.
    let dying = UnixListener::bind(&socket).unwrap();
    let dying_socket = socket.clone();
    let gone = std::thread::spawn(move || {
        let (stream, _) = dying.accept().unwrap();
        let mut input = BufReader::new(stream.try_clone().unwrap());
        let (header, _) = read_frame(&mut input).unwrap().unwrap();
        let Envelope { id, request } = decode::<Envelope>(&header).unwrap();
        assert!(matches!(request, Request::Hello { .. }));
        let refusal = HostFrame::Reply {
            id,
            ok: None,
            error: Some(crate::terminal::host::server::RETIRING.to_owned()),
        };
        write_frame(&mut &stream, &refusal, &[]).unwrap();
        drop(input);
        drop(stream);
        // The name goes before the listener does, as a real host's exit
        // leaves it: whoever sees the refusal may bind it the moment it is
        // free.
        let _ = std::fs::remove_file(&dying_socket);
        drop(dying);
    });

    let starts = Arc::new(AtomicUsize::new(0));
    // The replacement host takes the one connection this app opens to it.
    let starter = {
        let starts = starts.clone();
        move |config: &HostConfig| {
            starts.fetch_add(1, Ordering::AcqRel);
            let listener = UnixListener::bind(
                config
                    .dir
                    .join(crate::terminal::host::socket_name(PROTOCOL)),
            )
            .map_err(|e| e.to_string())?;
            std::thread::spawn(move || {
                let Ok((stream, _)) = listener.accept() else {
                    return;
                };
                let writer: Writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
                serve(
                    PROTOCOL,
                    stream,
                    writer,
                    &AtomicUsize::new(0),
                    &AtomicBool::new(false),
                    &AtomicUsize::new(0),
                    &Mutex::new(Vec::new()),
                );
            });
            Ok(())
        }
    };
    let client = HostClient::for_unit_test_with_shared_state(
        HostConfig {
            dir: dir.path().to_path_buf(),
            binary: None,
            idle_exit: None,
            log_dir: None,
        },
        Default::default(),
        Default::default(),
        starter,
    );
    let connected = client.connect();
    gone.join().unwrap();
    assert_eq!(connected, Ok(()), "a retiring host's refusal is not fatal");
    assert_eq!(starts.load(Ordering::Acquire), 1, "one replacement host");
    assert!(
        client.trouble().is_empty(),
        "nothing went wrong that the user should see: {:?}",
        client.trouble()
    );
}

#[test]
fn failed_attach_tracked_restores_viewed_state_and_allows_reattach() {
    let dir = tempfile::Builder::new()
        .prefix("at")
        .tempdir_in(std::env::temp_dir().canonicalize().unwrap())
        .unwrap();
    let socket = dir
        .path()
        .join(crate::terminal::host::socket_name(PROTOCOL));
    let listener = UnixListener::bind(&socket).unwrap();
    listener.set_nonblocking(true).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let attach_tracked_calls = Arc::new(AtomicUsize::new(0));
    let stop_srv = stop.clone();
    let calls_srv = attach_tracked_calls.clone();
    let server = std::thread::spawn(move || {
        while !stop_srv.load(Ordering::Acquire) {
            let Ok((stream, _)) = listener.accept() else {
                std::thread::sleep(Duration::from_millis(100));
                continue;
            };
            stream.set_nonblocking(false).unwrap();
            let writer = Arc::new(Mutex::new(stream.try_clone().unwrap()));
            let calls_conn = calls_srv.clone();
            std::thread::spawn(move || {
                let mut input = BufReader::new(stream);
                while let Ok(Some((header, _))) = read_frame(&mut input) {
                    let Ok(Envelope { id, request }) = decode::<Envelope>(&header) else {
                        return;
                    };
                    let reply = match request {
                        Request::Limit { .. } | Request::Stall { .. } | Request::Forget { .. } => {
                            continue
                        }
                        Request::Hello { .. } => HostFrame::Reply {
                            id,
                            ok: Some(
                                serde_json::to_value(Hello {
                                    protocol: PROTOCOL,
                                    build: crate::updates::CURRENT_VERSION.to_owned(),
                                    pid: std::process::id(),
                                    sessions: 1,
                                    negotiated_protocol: None,
                                    granted_capabilities: None,
                                })
                                .unwrap(),
                            ),
                            error: None,
                        },
                        Request::List => HostFrame::Reply {
                            id,
                            ok: Some(
                                serde_json::to_value(vec![TerminalListing {
                                    id: "term-tracked".into(),
                                    shell: "sh".into(),
                                    cwd: "/".into(),
                                    repo: "/".into(),
                                    launcher: None,
                                    run_id: Some("run-tracked-1".into()),
                                    detached: true,
                                    ending: false,
                                    parent_session_id: None,
                                    title: None,
                                    name: None,
                                    quiet_ms: None,
                                    protected: false,
                                    runner: None,
                                    runner_session_id: None,
                                    isolation: None,
                                }])
                                .unwrap(),
                            ),
                            error: None,
                        },
                        Request::Receipts => HostFrame::Reply {
                            id,
                            ok: Some(serde_json::to_value(Vec::<WireEnded>::new()).unwrap()),
                            error: None,
                        },
                        Request::AttachTracked { .. } => {
                            let n = calls_conn.fetch_add(1, Ordering::AcqRel);
                            if n == 0 {
                                // Exercise the Err branch.
                                HostFrame::Reply {
                                    id,
                                    ok: None,
                                    error: Some("simulated attach_tracked error".into()),
                                }
                            } else {
                                // Exercise the Ok(None) branch.
                                HostFrame::Reply {
                                    id,
                                    ok: Some(serde_json::Value::Null),
                                    error: None,
                                }
                            }
                        }
                        Request::Attach { session, .. } => HostFrame::Reply {
                            id,
                            ok: Some(
                                serde_json::to_value(TerminalSpawned {
                                    id: session,
                                    shell: "sh".into(),
                                    cwd: "/".into(),
                                    isolation: None,
                                })
                                .unwrap(),
                            ),
                            error: None,
                        },
                        _ => HostFrame::Reply {
                            id,
                            ok: Some(serde_json::Value::Null),
                            error: None,
                        },
                    };
                    if write_frame(&mut *writer.lock().unwrap(), &reply, &[]).is_err() {
                        return;
                    }
                }
            });
        }
    });

    let client = HostClient::for_unit_test_with_shared_state(
        HostConfig {
            dir: dir.path().to_path_buf(),
            binary: Some("/nonexistent/gitpulse-ptyd".into()),
            idle_exit: None,
            log_dir: None,
        },
        Default::default(),
        Default::default(),
        |_| Err("test starter should not be invoked".into()),
    );
    client.connect().unwrap();

    let sink = || OutputSink::channel(tauri::ipc::Channel::new(|_| Ok(())));

    // 1. Err from AttachTracked must restore proxy.viewed = false.
    assert!(client
        .attach_tracked("run-tracked-1", 24, 80, sink())
        .is_none());
    assert_eq!(
        attach_tracked_calls.load(Ordering::Acquire),
        1,
        "first attach_tracked must send Request::AttachTracked"
    );
    assert!(
        !lock(&client.inner.proxies)["term-tracked"].viewed,
        "proxy.viewed must be restored to false after Err from AttachTracked"
    );

    // 2. Ok(None) from AttachTracked must also restore proxy.viewed = false.
    assert!(client
        .attach_tracked("run-tracked-1", 24, 80, sink())
        .is_none());
    assert_eq!(
        attach_tracked_calls.load(Ordering::Acquire),
        2,
        "second attach_tracked must send Request::AttachTracked"
    );
    assert!(
        !lock(&client.inner.proxies)["term-tracked"].viewed,
        "proxy.viewed must be restored to false after Ok(None) from AttachTracked"
    );

    // 3. Subsequent HostClient::attach must succeed instead of failing with
    //    "This terminal is already shown in a tab.".
    let attached = client.attach("term-tracked", 24, 80, sink());
    assert!(
        attached.is_ok(),
        "reattach after failed attach_tracked must succeed, got: {attached:?}"
    );
    assert!(lock(&client.inner.proxies)["term-tracked"].viewed);

    // 4. If a session is already viewed and attach_tracked fails, proxy.viewed
    //    must remain true rather than being cleared to false.
    assert!(client
        .attach_tracked("run-tracked-1", 24, 80, sink())
        .is_none());
    assert_eq!(
        attach_tracked_calls.load(Ordering::Acquire),
        3,
        "third attach_tracked must send Request::AttachTracked"
    );
    assert!(
        lock(&client.inner.proxies)["term-tracked"].viewed,
        "proxy.viewed must preserve true when an already-viewed attach_tracked fails"
    );

    stop.store(true, Ordering::Release);
    let _ = server.join();
}
