//! The terminal host (`gitpulse-ptyd`) end to end: a real host process, real
//! PTYs, real shells, and — for the cases the host exists for — a real "app"
//! process that is SIGKILLed with its sessions open.
//!
//! The killed app is this test binary run again as a child, selected by
//! `HOST_TEST_CHILD`: it starts sessions in the host and then waits to be
//! killed. The parent is the next app: it connects to the same host directory
//! and must find what the dead one left.
#![cfg(unix)]
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use std::path::{Path, PathBuf};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::Listener;
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::terminal::host::client::HostConfig;
use waylode_lib::terminal::{
    attach_session, kill_session, list_sessions, spawn_session, write_to_session, KillOrigin,
    OutputSink, TerminalSessions,
};

mod common;

const CHILD_ENV: &str = "HOST_TEST_CHILD";
const DIR_ENV: &str = "HOST_TEST_DIR";
const REPO_ENV: &str = "HOST_TEST_REPO";

fn host_binary() -> PathBuf {
    PathBuf::from(env!("CARGO_BIN_EXE_waylode-ptyd"))
}

/// A host directory short enough for `sun_path`, canonical so no component
/// is a link.
fn host_dir() -> tempfile::TempDir {
    let base = std::env::temp_dir().canonicalize().unwrap();
    tempfile::Builder::new()
        .prefix("ph")
        .tempdir_in(base)
        .unwrap()
}

/// A registry on a host in `dir`. The host logs into `dir/logs`
/// (`GITPULSE_LOG_DIR`), never into the user's real log.
fn terminals(dir: &Path) -> TerminalSessions {
    TerminalSessions::with_host(HostConfig {
        dir: dir.to_path_buf(),
        binary: Some(host_binary()),
        idle_exit: Some(Duration::from_secs(3)),
        log_dir: Some(dir.join("logs")),
    })
}

fn repo() -> tempfile::TempDir {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let dir = tempfile::tempdir().unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(dir.path())
        .status_locked()
        .unwrap()
        .success());
    // Saved, in the hermetic home: the host is another process, and a
    // session grant never reaches another process (`repository_trust::grant`).
    let path = dir.path().to_str().unwrap();
    let preview = waylode_lib::repository_trust::inspect(path).unwrap();
    waylode_lib::repository_trust::grant(path, &preview.identity, true).unwrap();
    dir
}

/// The host runs the trust check itself, in the process that forks: a
/// repository this app trusted only for its own session is refused there.
#[test]
fn trust_is_checked_in_the_host_and_a_session_grant_does_not_reach_it() {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let dir = host_dir();
    let repo = tempfile::tempdir().unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(repo.path())
        .status_locked()
        .unwrap()
        .success());
    let path = repo.path().to_str().unwrap();
    let preview = waylode_lib::repository_trust::inspect(path).unwrap();
    waylode_lib::repository_trust::grant(path, &preview.identity, false).unwrap();
    let app = App::new(dir.path());
    let _stop = Stop(app.state.clone());
    let refused = spawn_session(
        app.app.handle(),
        &app.state,
        path,
        24,
        80,
        Some("/bin/sh".into()),
        Some(vec!["-c".into(), "exit 0".into()]),
        None,
        app.sink(),
    )
    .unwrap_err();
    assert!(
        refused.contains("REPOSITORY_TRUST_REQUIRED"),
        "{refused}",
        refused = refused.message()
    );
    assert!(list_sessions(&app.state).unwrap().is_empty());
}

/// Each session's output messages, in arrival order.
type Output = Arc<Mutex<Vec<(String, Vec<u8>)>>>;

/// What one app sees: output per session (acknowledged as it arrives, as a
/// view does), losses and exits.
struct App {
    app: tauri::App<tauri::test::MockRuntime>,
    state: TerminalSessions,
    output: Output,
    losses: Arc<Mutex<Vec<serde_json::Value>>>,
    exits: mpsc::Receiver<serde_json::Value>,
}

impl App {
    fn new(dir: &Path) -> Self {
        let app = tauri::test::mock_builder()
            .build(waylode_lib::context())
            .unwrap();
        let state = terminals(dir);
        state.bind_app(app.handle());
        let output: Output = Arc::default();
        let (seen, acks) = (output.clone(), state.clone());
        app.listen_any("terminal-output", move |event| {
            let data: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
            let id = data["id"].as_str().unwrap().to_string();
            let bytes = STANDARD.decode(data["data_b64"].as_str().unwrap()).unwrap();
            let _ = waylode_lib::terminal::acknowledge_output(&acks, &id, bytes.len());
            seen.lock().unwrap().push((id, bytes));
        });
        let losses: Arc<Mutex<Vec<serde_json::Value>>> = Arc::default();
        let lost = losses.clone();
        app.listen_any("terminal-loss", move |event| {
            lost.lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap());
        });
        let (send, exits) = mpsc::channel();
        app.listen_any("terminal-exit", move |event| {
            let _ = send.send(serde_json::from_str(event.payload()).unwrap());
        });
        App {
            app,
            state,
            output,
            losses,
            exits,
        }
    }

    fn sink(&self) -> OutputSink {
        OutputSink::events(self.app.handle())
    }

    fn shell(&self, repo: &Path, script: &str) -> String {
        spawn_session(
            self.app.handle(),
            &self.state,
            repo.to_str().unwrap(),
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec!["-c".into(), script.into()]),
            None,
            self.sink(),
        )
        .unwrap()
        .id
    }

    fn text(&self, session: &str) -> String {
        let output = self.output.lock().unwrap();
        let bytes: Vec<u8> = output
            .iter()
            .filter(|(id, _)| id == session)
            .flat_map(|(_, b)| b.clone())
            .collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    fn exit_of(&self, session: &str, within: Duration) -> serde_json::Value {
        let deadline = Instant::now() + within;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            let exit = self
                .exits
                .recv_timeout(left)
                .unwrap_or_else(|_| panic!("no exit for {session} within {within:?}"));
            if exit["id"] == session {
                return exit;
            }
        }
    }
}

fn wait_for(within: Duration, done: impl Fn() -> bool) -> bool {
    let deadline = Instant::now() + within;
    while !done() {
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    true
}

struct Stop(TerminalSessions);
impl Drop for Stop {
    fn drop(&mut self) {
        if let Err(error) = waylode_lib::terminal::shutdown_sessions(&self.0) {
            eprintln!("host test cleanup incomplete: {error}");
        }
    }
}

#[test]
fn a_shell_in_the_host_is_typed_into_and_reports_its_real_exit() {
    let dir = host_dir();
    let repo = repo();
    let app = App::new(dir.path());
    let _stop = Stop(app.state.clone());
    assert_eq!(app.state.backend(), "host");
    let id = app.shell(
        repo.path(),
        "printf 'ready\\n'; read line; printf 'got-%s\\n' \"$line\"; exit 7",
    );
    assert!(
        wait_for(Duration::from_secs(10), || app.text(&id).contains("ready")),
        "{:?}",
        app.text(&id)
    );
    write_to_session(&app.state, &id, "abc\n").unwrap();
    let exit = app.exit_of(&id, Duration::from_secs(10));
    assert!(app.text(&id).contains("got-abc"), "{:?}", app.text(&id));
    assert_eq!(exit["exit_code"], 7);
    assert_eq!(exit["reaped"], true);
    assert!(list_sessions(&app.state).unwrap().is_empty());
}

#[test]
fn the_host_socket_and_its_directory_are_the_users_alone() {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    let dir = host_dir();
    let repo = repo();
    let app = App::new(dir.path());
    let _stop = Stop(app.state.clone());
    let id = app.shell(repo.path(), "read x");
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    let socket = dir.path().join(waylode_lib::terminal::host::socket_name(
        waylode_lib::terminal::host::PROTOCOL,
    ));
    assert!(std::fs::metadata(&socket).unwrap().file_type().is_socket());
    assert_eq!(mode(&socket), 0o600);
    assert_eq!(mode(dir.path()), 0o700);
    assert_eq!(mode(&dir.path().join("receipts")), 0o700);
    assert_eq!(
        mode(&dir.path().join(format!("receipts/{id}.jsonl"))),
        0o600
    );
    kill_session(&app.state, &id, KillOrigin::Unspecified).unwrap();
}

/// The child half of the crash tests: an app that starts sessions in the host,
/// says which, and waits to be killed.
#[test]
#[ignore = "run only as the killed app of the crash tests"]
fn crash_child_app() {
    if std::env::var(CHILD_ENV).as_deref() != Ok("1") {
        return;
    }
    let dir = PathBuf::from(std::env::var(DIR_ENV).unwrap());
    let repo = PathBuf::from(std::env::var(REPO_ENV).unwrap());
    let app = App::new(&dir);
    // A shell that never repaints, printing a marker before and after the
    // app dies, then waiting for input; and one that exits on its own, with
    // a code, while no app is there.
    let talker = app.shell(
        &repo,
        "printf 'before-crash\\n'; sleep 1.5; printf 'after-crash\\n'; read line; printf 'typed-%s\\n' \"$line\"; read again",
    );
    let quitter = app.shell(&repo, "sleep 1.5; exit 42");
    assert!(wait_for(Duration::from_secs(10), || app
        .text(&talker)
        .contains("before-crash")));
    println!("SESSIONS {talker} {quitter}");
    std::thread::sleep(Duration::from_secs(600));
}

/// Starts the child app and returns it with the two session ids it printed.
fn start_child_app(dir: &Path, repo: &Path) -> (std::process::Child, String, String) {
    use std::io::BufRead;
    let mut child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "crash_child_app",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ENV, "1")
        .env(DIR_ENV, dir)
        .env(REPO_ENV, repo)
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn_locked()
        .unwrap();
    let stdout = child.stdout.take().unwrap();
    let stderr = child.stderr.take().unwrap();
    let said: Arc<Mutex<String>> = Arc::default();
    {
        let said = said.clone();
        std::thread::spawn(move || {
            use std::io::Read;
            let mut text = String::new();
            let _ = std::io::BufReader::new(stderr).read_to_string(&mut text);
            said.lock().unwrap().push_str(&text);
        });
    }
    let (send, got) = mpsc::channel();
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(stdout)
            .lines()
            .map_while(Result::ok)
        {
            // libtest prints the test's name on the same line first.
            match line.split_once("SESSIONS ") {
                Some((_, ids)) => {
                    let _ = send.send(Ok(ids.to_string()));
                }
                None => {
                    let _ = send.send(Err(line));
                }
            }
        }
    });
    let mut seen = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(30);
    let ids = loop {
        match got.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Ok(ids)) => break ids,
            Ok(Err(line)) => seen.push(line),
            Err(_) => {
                let _ = child.kill();
                let _ = child.wait();
                std::thread::sleep(Duration::from_millis(200));
                panic!(
                    "the child app never started its sessions; it printed {seen:#?} and said {:?}",
                    said.lock().unwrap()
                );
            }
        }
    };
    let mut ids = ids.split_whitespace().map(str::to_owned);
    (child, ids.next().unwrap(), ids.next().unwrap())
}

/// AC: SIGKILL of the app leaves every hosted session running; the next app
/// lists them, reattaches with what was printed replayed from the host's ring,
/// and can type into them. A session that ended while no app was there is
/// reported with its real exit status.
#[test]
fn sessions_outlive_a_sigkilled_app_and_the_next_app_takes_them_over() {
    let dir = host_dir();
    let repo = repo();
    let (mut child, talker, quitter) = start_child_app(dir.path(), repo.path());
    // SIGKILL: no teardown, no goodbye, no flush.
    // SAFETY: a pid this test spawned and has not reaped.
    assert_eq!(unsafe { libc::kill(child.id() as i32, libc::SIGKILL) }, 0);
    child.wait().unwrap();
    // Long enough for the talker to print after the crash and the quitter
    // to exit while no app is connected.
    std::thread::sleep(Duration::from_secs(3));

    let app = App::new(dir.path());
    let _stop = Stop(app.state.clone());
    app.state.connect_host().unwrap();
    // The quitter ended while no app was there: its exit, with its code, is
    // recorded now.
    let exit = app.exit_of(&quitter, Duration::from_secs(10));
    assert_eq!(exit["exit_code"], 42);
    assert_eq!(exit["reaped"], true);

    let listed = list_sessions(&app.state).unwrap();
    assert_eq!(listed.len(), 1, "{listed:?}");
    assert_eq!(listed[0].id, talker);
    assert!(listed[0].detached, "the dead app's view is gone");

    attach_session(&app.state, &talker, 24, 80, app.sink()).unwrap();
    // Replayed from the ring: what it printed before and after the crash.
    let text = app.text(&talker);
    assert!(text.contains("before-crash"), "{text:?}");
    assert!(text.contains("after-crash"), "{text:?}");
    assert!(
        text.find("before-crash") < text.find("after-crash"),
        "replayed in order: {text:?}"
    );
    write_to_session(&app.state, &talker, "hello\n").unwrap();
    assert!(
        wait_for(Duration::from_secs(10), || app
            .text(&talker)
            .contains("typed-hello")),
        "{:?}",
        app.text(&talker)
    );
    assert!(
        app.losses.lock().unwrap().is_empty(),
        "nothing was lost: the ring held it all"
    );
    kill_session(&app.state, &talker, KillOrigin::Unspecified).unwrap();
    assert!(list_sessions(&app.state).unwrap().is_empty());
}

/// AC: "leave running" on quit lets the host go without stopping anything,
/// and the next launch finds the session.
#[test]
fn a_quit_that_leaves_sessions_running_disconnects_and_the_next_app_finds_them() {
    let dir = host_dir();
    let repo = repo();
    let first = App::new(dir.path());
    let id = first.shell(repo.path(), "printf 'still-here\\n'; read x");
    assert!(wait_for(Duration::from_secs(10), || first
        .text(&id)
        .contains("still-here")));
    assert!(
        first.state.leaves_sessions_running(),
        "the default for a host"
    );
    waylode_lib::teardown::close_terminals(&first.state);
    drop(first);

    let next = App::new(dir.path());
    let _stop = Stop(next.state.clone());
    let listed = list_sessions(&next.state).unwrap();
    assert_eq!(
        listed.iter().map(|l| l.id.as_str()).collect::<Vec<_>>(),
        vec![id.as_str()]
    );
    attach_session(&next.state, &id, 24, 80, next.sink()).unwrap();
    assert!(next.text(&id).contains("still-here"));
}

/// AC: "stop sessions" on quit stops them, and their exits are recorded.
#[test]
fn a_quit_that_stops_sessions_stops_them() {
    let dir = host_dir();
    let repo = repo();
    let app = App::new(dir.path());
    let id = app.shell(repo.path(), "read x");
    app.state.set_leave_running(false);
    assert!(!app.state.leaves_sessions_running());
    waylode_lib::teardown::close_terminals(&app.state);
    let exit = app.exit_of(&id, Duration::from_secs(10));
    assert_eq!(exit["reaped"], true);
    let next = App::new(dir.path());
    let _stop = Stop(next.state.clone());
    assert!(list_sessions(&next.state).unwrap().is_empty());
}

/// A fake host of another protocol in the host directory, answering the
/// frozen hello with `sessions`, and recording whether it was asked to retire.
fn fake_host(dir: &Path, protocol: u32, sessions: usize) -> Arc<Mutex<Vec<String>>> {
    use waylode_lib::terminal::host::proto;
    let path = dir.join(waylode_lib::terminal::host::socket_name(protocol));
    std::fs::create_dir_all(dir).unwrap();
    let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
    let asked: Arc<Mutex<Vec<String>>> = Arc::default();
    let record = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            let Ok(Some((header, _))) = proto::read_frame(&mut stream) else {
                continue;
            };
            let request: serde_json::Value = serde_json::from_slice(&header).unwrap();
            let op = request["op"].as_str().unwrap_or("").to_string();
            record.lock().unwrap().push(op.clone());
            let ok = match op.as_str() {
                "hello" => {
                    serde_json::json!({"protocol": protocol, "build": "0.0.1-old", "pid": 4242, "sessions": sessions})
                }
                "retire" => serde_json::json!({"retired": sessions == 0, "sessions": sessions}),
                _ => serde_json::json!(null),
            };
            let _ = proto::write_frame(
                &mut stream,
                &serde_json::json!({"kind": "reply", "id": request["id"], "ok": ok}),
                &[],
            );
        }
    });
    asked
}

/// AC: version skew is detected and reported, never silently mis-spoken: a
/// host of another protocol with sessions is left running and named; an idle
/// one is asked to go.
#[test]
fn a_host_of_another_protocol_is_reported_with_its_sessions_or_retired_when_idle() {
    let dir = host_dir();
    let busy = fake_host(dir.path(), 999, 3);
    let idle = fake_host(dir.path(), 998, 0);
    let app = App::new(dir.path());
    let _stop = Stop(app.state.clone());
    app.state.connect_host().unwrap();
    let trouble = app.state.host_trouble();
    assert_eq!(trouble.len(), 1, "{trouble:?}");
    assert!(trouble[0].contains("protocol 999"), "{trouble:?}");
    assert!(trouble[0].contains("3 session(s)"), "{trouble:?}");
    assert!(trouble[0].contains("0.0.1-old"), "{trouble:?}");
    assert_eq!(
        *busy.lock().unwrap(),
        vec!["hello"],
        "a busy host is not asked to retire"
    );
    assert_eq!(*idle.lock().unwrap(), vec!["hello", "retire"]);
}

/// A host that answers with another protocol on this version's own socket is
/// refused, and every call says why.
#[test]
fn a_host_that_answers_with_another_protocol_is_refused_by_name() {
    let dir = host_dir();
    let protocol = waylode_lib::terminal::host::PROTOCOL;
    // A fake on this version's own socket name, speaking another version.
    {
        use waylode_lib::terminal::host::proto;
        let path = dir
            .path()
            .join(waylode_lib::terminal::host::socket_name(protocol));
        let listener = std::os::unix::net::UnixListener::bind(&path).unwrap();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { return };
                let Ok(Some((header, _))) = proto::read_frame(&mut stream) else {
                    continue;
                };
                let request: serde_json::Value = serde_json::from_slice(&header).unwrap();
                let _ = proto::write_frame(
                    &mut stream,
                    &serde_json::json!({"kind": "reply", "id": request["id"], "ok": {"protocol": protocol + 1, "build": "x", "pid": 1, "sessions": 0}}),
                    &[],
                );
            }
        });
    }
    let state = terminals(dir.path());
    let error = list_sessions(&state).unwrap_err();
    assert!(
        error.contains(&format!("speaks protocol {}", protocol + 1)),
        "{error}"
    );
    assert!(!state.host_trouble().is_empty());
}

fn transcript_text(
    state: &TerminalSessions,
    session: &str,
) -> (String, waylode_lib::terminal::TranscriptTail) {
    match waylode_lib::terminal::session_transcript(state, session, 64 * 1024, false, None).unwrap()
    {
        waylode_lib::terminal::TranscriptRead::Found(tail) => (
            String::from_utf8_lossy(&STANDARD.decode(&tail.data_b64).unwrap()).into_owned(),
            tail,
        ),
        _other => panic!("expected a transcript, got another read"),
    }
}

/// A finished run's output outlives the app that ran it and the host that held
/// it: the host exits when it has no app and no sessions, and a host started
/// afterwards reads what the first one wrote.
#[test]
fn a_finished_sessions_output_is_read_back_after_the_app_and_the_host_restart() {
    let dir = host_dir();
    let repo = repo();
    let first = App::new(dir.path());
    let id = first.shell(
        repo.path(),
        "printf 'line-one\\n'; printf 'line-two\\n'; exit 3",
    );
    let exit = first.exit_of(&id, Duration::from_secs(10));
    assert_eq!(exit["exit_code"], 3);
    let (text, tail) = transcript_text(&first.state, &id);
    assert!(
        text.contains("line-one") && text.contains("line-two"),
        "{text:?}"
    );
    assert!(!tail.truncated && tail.gap_markers == 0);
    // The exit event is sent from the reader just before it lets go of the
    // session's ring, which is what ends the transcript.
    assert!(wait_for(Duration::from_secs(5), || !transcript_text(
        &first.state,
        &id
    )
    .1
    .live));
    let host = first.state.host_pid().expect("a host");
    waylode_lib::teardown::close_terminals(&first.state);
    drop(first);
    // SAFETY: signal 0 only asks whether the process exists.
    let gone = || unsafe { libc::kill(host as i32, 0) } != 0;
    assert!(
        wait_for(Duration::from_secs(20), gone),
        "the idle host should have exited"
    );

    let next = App::new(dir.path());
    let _stop = Stop(next.state.clone());
    let (again, _) = transcript_text(&next.state, &id);
    assert_eq!(
        again, text,
        "the same output, from a different host process"
    );
    assert_ne!(next.state.host_pid(), Some(host));
    assert_eq!(
        waylode_lib::terminal::session_transcript(&next.state, "term-1-1", 100, false, None)
            .unwrap(),
        waylode_lib::terminal::TranscriptRead::Missing,
        "a session the host never ran is missing, not unreadable"
    );
}

/// Output printed while no app was connected is in the transcript: the copy is
/// taken from the ring, which sees held output as well as delivered.
#[test]
fn output_printed_while_no_app_was_there_is_in_the_transcript() {
    let dir = host_dir();
    let repo = repo();
    // The shell prints the second line only once the test says go, and says
    // when it has: no app is attached for either, and nothing here is a guess
    // at how long that takes.
    let (go, printed) = (dir.path().join("go"), dir.path().join("printed"));
    let first = App::new(dir.path());
    let id = first.shell(
        repo.path(),
        &format!(
            "printf 'before\\n'; while [ ! -e '{}' ]; do sleep 0.05; done; \
             printf 'while-away\\n'; : > '{}'; read x",
            go.display(),
            printed.display()
        ),
    );
    assert!(wait_for(Duration::from_secs(10), || first
        .text(&id)
        .contains("before")));
    waylode_lib::teardown::close_terminals(&first.state);
    drop(first);
    std::fs::write(&go, b"").unwrap();
    assert!(
        wait_for(Duration::from_secs(10), || printed.exists()),
        "the shell never printed the second line"
    );

    let next = App::new(dir.path());
    let _stop = Stop(next.state.clone());
    let seen = std::cell::RefCell::new((String::new(), None));
    let arrived = wait_for(Duration::from_secs(10), || {
        let read =
            waylode_lib::terminal::session_transcript(&next.state, &id, 64 * 1024, false, None);
        let now = match read {
            Ok(waylode_lib::terminal::TranscriptRead::Found(tail)) => (
                String::from_utf8_lossy(&STANDARD.decode(&tail.data_b64).unwrap()).into_owned(),
                Some(tail),
            ),
            _ => (String::new(), None),
        };
        let done = now.0.contains("while-away");
        *seen.borrow_mut() = now;
        done
    });
    let (text, tail) = seen.into_inner();
    assert!(arrived, "{text:?}");
    let tail = tail.expect("a transcript was read");
    assert!(
        text.contains("before") && text.contains("while-away"),
        "{text:?}"
    );
    assert!(tail.live, "the session is still running");
}

/// A missing terminal host binary must fail closed rather than falling back to
/// running PTYs inside the app process.
#[test]
fn a_missing_host_binary_fails_closed_instead_of_running_in_process() {
    let dir = host_dir();
    let state = TerminalSessions::with_host(HostConfig {
        dir: dir.path().to_path_buf(),
        binary: Some(PathBuf::from("/nonexistent/gitpulse-ptyd")),
        idle_exit: Some(Duration::from_secs(3)),
        log_dir: Some(dir.path().join("logs")),
    });
    assert!(
        waylode_lib::terminal::session_transcript(&state, "term-1-1", 100, false, None).is_err()
    );
    assert!(list_sessions(&state).is_err());
    assert!(
        !state.host_trouble().is_empty(),
        "failed host launch must record a trouble message"
    );
}

/// A detached Unix session printing >2 MiB restores the full 2+ MiB transcript
/// on reattach via paced 64 KiB replay frames without triggering OutputFlow
/// stall shedding or emitting a terminal-loss notice.
#[test]
fn detached_session_over_2_mib_restores_full_output_without_stall_shedding() {
    let dir = host_dir();
    let repo = repo();
    let (go, done) = (dir.path().join("go"), dir.path().join("done"));
    let first = App::new(dir.path());
    let id = first.shell(
        repo.path(),
        &format!(
            "printf 'ready\\n'; while [ ! -e '{}' ]; do sleep 0.05; done; \
             printf 'START_2MIB_MARKER\\n'; \
             head -c 2300000 /dev/zero | tr '\\0' X; \
             printf '\\nEND_2MIB_MARKER\\n'; \
             : > '{}'; read x",
            go.display(),
            done.display()
        ),
    );
    assert!(wait_for(Duration::from_secs(10), || first
        .text(&id)
        .contains("ready")));
    waylode_lib::teardown::close_terminals(&first.state);
    drop(first);

    std::fs::write(&go, b"").unwrap();
    assert!(
        wait_for(Duration::from_secs(15), || done.exists()),
        "detached shell never finished printing >2 MiB"
    );

    let next = App::new(dir.path());
    let _stop = Stop(next.state.clone());
    attach_session(&next.state, &id, 24, 80, next.sink()).unwrap();
    assert!(
        wait_for(Duration::from_secs(10), || next
            .text(&id)
            .contains("END_2MIB_MARKER")),
        "reattach replay never delivered END_2MIB_MARKER"
    );
    let text = next.text(&id);
    assert!(
        text.contains("START_2MIB_MARKER"),
        "expected >2 MiB durable transcript to retain START_2MIB_MARKER (got {} bytes)",
        text.len()
    );
    assert!(
        text.len() >= 2_300_000,
        "expected at least 2.3 MB replayed, got {}",
        text.len()
    );
    assert!(
        next.losses.lock().unwrap().is_empty(),
        "unexpected terminal-loss during >2 MiB replay: {:?}",
        *next.losses.lock().unwrap()
    );
}

/// Live PTY bytes produced while paced transcript replay is streaming are
/// buffered in the handoff queue and arrive strictly after the replay with no
/// interleaving.
#[test]
fn live_output_during_paced_replay_arrives_strictly_after_replay_without_interleaving() {
    let dir = host_dir();
    let repo = repo();
    let (go_replay, replay_ready, go_live, live_done) = (
        dir.path().join("go_replay"),
        dir.path().join("replay_ready"),
        dir.path().join("go_live"),
        dir.path().join("live_done"),
    );
    let first = App::new(dir.path());
    let id = first.shell(
        repo.path(),
        &format!(
            "printf 'ready\\n'; while [ ! -e '{}' ]; do sleep 0.05; done; \
             head -c 1500000 /dev/zero | tr '\\0' R; \
             printf '\\nREPLAY_END_SENTINEL\\n'; \
             : > '{}'; \
             while [ ! -e '{}' ]; do sleep 0.01; done; \
             i=1; while [ $i -le 40 ]; do printf 'LIVE_LINE_%02d\\n' $i; i=$((i+1)); done; \
             : > '{}'; read x",
            go_replay.display(),
            replay_ready.display(),
            go_live.display(),
            live_done.display()
        ),
    );
    assert!(wait_for(Duration::from_secs(10), || first
        .text(&id)
        .contains("ready")));
    waylode_lib::teardown::close_terminals(&first.state);
    drop(first);

    std::fs::write(&go_replay, b"").unwrap();
    assert!(
        wait_for(Duration::from_secs(15), || replay_ready.exists()),
        "detached shell never finished printing replay payload"
    );

    let next = App::new(dir.path());
    let _stop = Stop(next.state.clone());
    // Trigger live PTY output concurrently with paced attach replay.
    let go_live_bg = go_live.clone();
    let trigger = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(5));
        let _ = std::fs::write(&go_live_bg, b"");
    });
    attach_session(&next.state, &id, 24, 80, next.sink()).unwrap();
    trigger.join().unwrap();

    assert!(
        wait_for(Duration::from_secs(10), || live_done.exists()
            && next.text(&id).contains("LIVE_LINE_40")),
        "live output never finished arriving after attach"
    );
    let text = next.text(&id);
    let replay_end = text
        .find("REPLAY_END_SENTINEL")
        .expect("REPLAY_END_SENTINEL must be present");
    let mut prev_pos = replay_end;
    for i in 1..=40 {
        let marker = format!("LIVE_LINE_{i:02}");
        let pos = text[prev_pos..]
            .find(&marker)
            .map(|off| prev_pos + off)
            .unwrap_or_else(|| panic!("{marker} missing or out of order after replay"));
        assert!(
            pos > prev_pos,
            "{marker} appeared at {pos} <= previous {prev_pos}"
        );
        prev_pos = pos;
    }
    let after_sentinel = &text[replay_end + "REPLAY_END_SENTINEL".len()..];
    assert!(
        !after_sentinel.contains("RRRR"),
        "replay bytes interleaved into live output after REPLAY_END_SENTINEL"
    );
}

/// If a session's transcript file is missing or unreadable on disk, attach falls
/// back gracefully to the 512 KiB in-memory Ring and emits a TerminalLossPayload.
#[test]
fn missing_transcript_falls_back_to_512_kib_ring_and_emits_loss_notice() {
    let dir = host_dir();
    let repo = repo();
    let (go, done) = (dir.path().join("go"), dir.path().join("done"));
    let first = App::new(dir.path());
    let id = first.shell(
        repo.path(),
        &format!(
            "printf 'ready\\n'; while [ ! -e '{}' ]; do sleep 0.05; done; \
             printf 'OLD_START_MARKER\\n'; \
             head -c 700000 /dev/zero | tr '\\0' Z; \
             printf '\\nRING_TAIL_MARKER\\n'; \
             : > '{}'; read x",
            go.display(),
            done.display()
        ),
    );
    assert!(wait_for(Duration::from_secs(10), || first
        .text(&id)
        .contains("ready")));
    waylode_lib::teardown::close_terminals(&first.state);
    drop(first);

    std::fs::write(&go, b"").unwrap();
    assert!(
        wait_for(Duration::from_secs(15), || done.exists()),
        "detached shell never finished printing 700 KiB"
    );

    // Wait briefly for the transcript file to appear, then delete it to force
    // a missing/unreadable transcript fallback during attach.
    let tx_log = dir.path().join("transcripts").join(format!("{id}.log"));
    let _ = wait_for(Duration::from_secs(5), || tx_log.exists());
    let _ = std::fs::remove_file(&tx_log);
    let _ = std::fs::remove_file(dir.path().join("transcripts").join(format!("{id}.log.1")));

    let next = App::new(dir.path());
    let _stop = Stop(next.state.clone());
    attach_session(&next.state, &id, 24, 80, next.sink()).unwrap();
    assert!(
        wait_for(Duration::from_secs(10), || next
            .text(&id)
            .contains("RING_TAIL_MARKER")),
        "512 KiB ring fallback never delivered RING_TAIL_MARKER"
    );
    let text = next.text(&id);
    assert!(
        !text.contains("OLD_START_MARKER"),
        "expected fallback to 512 KiB ring (OLD_START_MARKER should be dropped)"
    );
    assert!(
        wait_for(Duration::from_secs(5), || !next
            .losses
            .lock()
            .unwrap()
            .is_empty()),
        "expected TerminalLossPayload when falling back from missing transcript to 512 KiB ring"
    );
}
