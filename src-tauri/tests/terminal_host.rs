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

#[cfg(target_os = "linux")]
fn count_open_fds(pid: u32) -> usize {
    std::fs::read_dir(format!("/proc/{pid}/fd"))
        .expect("read /proc/<pid>/fd")
        .count()
}

#[cfg(not(target_os = "linux"))]
fn count_open_fds(_pid: u32) -> usize {
    0
}

/// AC1 (Stress test): flooding 4 sessions must not delay `write_to_session`
/// (`write_blocking`) or `OutputSink` delivery on a 5th interactive session.
#[test]
fn flooding_four_sessions_does_not_delay_fifth_interactive_session() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tauri::ipc::{Channel, InvokeResponseBody};

    let dir = host_dir();
    let repo = repo();
    let app = App::new(dir.path());
    let _stop = Stop(app.state.clone());

    let flood_bytes: Vec<Arc<AtomicUsize>> =
        (0..4).map(|_| Arc::new(AtomicUsize::new(0))).collect();
    let mut flood_ids = Vec::new();
    for (i, counter) in flood_bytes.iter().enumerate() {
        let counter = counter.clone();
        let acks = app.state.clone();
        let session_id_holder: Arc<Mutex<Option<String>>> = Arc::default();
        let sid_ref = session_id_holder.clone();
        let ch = Channel::new(move |body| {
            if let InvokeResponseBody::Raw(bytes) = body {
                counter.fetch_add(bytes.len(), Ordering::Relaxed);
                if let Some(id) = sid_ref.lock().unwrap().as_deref() {
                    let _ = waylode_lib::terminal::acknowledge_output(&acks, id, bytes.len());
                }
            }
            Ok(())
        });
        let spawned = spawn_session(
            app.app.handle(),
            &app.state,
            repo.path().to_str().unwrap(),
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec![
                "-c".into(),
                format!(
                    "while true; do printf 'FLOOD-{i}-0123456789abcdef0123456789abcdef0123456789abcdef\\n'; done"
                ),
            ]),
            None,
            OutputSink::channel(ch),
        )
        .unwrap();
        *session_id_holder.lock().unwrap() = Some(spawned.id.clone());
        flood_ids.push(spawned.id);
    }

    // Confirm all 4 flooders are actively streaming output over their dedicated data sockets.
    for (i, counter) in flood_bytes.iter().enumerate() {
        assert!(
            wait_for(Duration::from_secs(10), || {
                counter.load(Ordering::Relaxed) >= 4096
            }),
            "flooder {i} never produced output"
        );
    }

    // Spawn 5th interactive session with its own dedicated OutputSink::channel.
    let (echo_tx, echo_rx) = mpsc::channel::<Vec<u8>>();
    let acks = app.state.clone();
    let interactive_id_holder: Arc<Mutex<Option<String>>> = Arc::default();
    let interactive_id_ref = interactive_id_holder.clone();
    let interactive_ch = Channel::new(move |body| {
        if let InvokeResponseBody::Raw(bytes) = body {
            if let Some(id) = interactive_id_ref.lock().unwrap().as_deref() {
                let _ = waylode_lib::terminal::acknowledge_output(&acks, id, bytes.len());
            }
            let _ = echo_tx.send(bytes);
        }
        Ok(())
    });
    let interactive = spawn_session(
        app.app.handle(),
        &app.state,
        repo.path().to_str().unwrap(),
        24,
        80,
        Some("/bin/sh".into()),
        Some(vec![
            "-c".into(),
            "printf 'READY\\n'; while IFS= read -r line; do printf 'ECHO:%s\\n' \"$line\"; done"
                .into(),
        ]),
        None,
        OutputSink::channel(interactive_ch),
    )
    .unwrap()
    .id;
    *interactive_id_holder.lock().unwrap() = Some(interactive.clone());

    let wait_for_marker =
        |rx: &mpsc::Receiver<Vec<u8>>, marker: &str, within: Duration| -> Duration {
            let started = Instant::now();
            let mut buf = String::new();
            while !buf.contains(marker) {
                let left = within.saturating_sub(started.elapsed());
                assert!(
                    !left.is_zero(),
                    "timed out after {within:?} waiting for {marker:?} (got {buf:?})"
                );
                let chunk = rx
                    .recv_timeout(left)
                    .unwrap_or_else(|_| panic!("timed out waiting for {marker:?} (got {buf:?})"));
                buf.push_str(&String::from_utf8_lossy(&chunk));
            }
            started.elapsed()
        };

    wait_for_marker(&echo_rx, "READY", Duration::from_secs(10));

    let mut worst_write = Duration::ZERO;
    let mut worst_rtt = Duration::ZERO;
    for step in 0..20 {
        let token = format!("ping-{step:02}");
        let t0 = Instant::now();
        write_to_session(&app.state, &interactive, &format!("{token}\n")).unwrap();
        let write_took = t0.elapsed();
        worst_write = worst_write.max(write_took);
        let expected = format!("ECHO:{token}");
        let rtt = t0.elapsed() + wait_for_marker(&echo_rx, &expected, Duration::from_secs(5));
        worst_rtt = worst_rtt.max(rtt);
    }

    assert!(
        worst_write < Duration::from_secs(1),
        "write_blocking on interactive session was delayed by flooders: {worst_write:?}"
    );
    assert!(
        worst_rtt < Duration::from_secs(2),
        "interactive echo round-trip was delayed by flooders: {worst_rtt:?}"
    );
}

/// AC2 (Fault-injection test): blocking one session's data socket past
/// `WRITE_DEADLINE` (5s) detaches only that session while the control socket
/// and sibling sessions stay connected and interactive.
#[test]
fn stalled_session_data_socket_detaches_only_that_session() {
    use std::io::BufReader;
    use std::os::unix::net::UnixStream;
    use waylode_lib::terminal::host::proto::{
        self, Envelope, HostFrame, Request, SessionEnvelope, SessionHostFrame, SessionRequest,
        PROTOCOL,
    };
    use waylode_lib::terminal::{Place, SpawnRequest, TerminalListing};

    let dir = host_dir();
    let repo = repo();
    // Bootstrap a real waylode-ptyd host via a temporary App, then disconnect
    // so our raw protocol-7 test client can take the single-app control slot.
    {
        let boot = App::new(dir.path());
        boot.state.connect_host().unwrap();
        boot.state.disconnect_host();
    }

    let socket = dir
        .path()
        .join(waylode_lib::terminal::host::socket_name(PROTOCOL));
    let mut ctrl = UnixStream::connect(&socket).expect("connect to waylode-ptyd");
    ctrl.set_read_timeout(Some(Duration::from_secs(15)))
        .unwrap();
    ctrl.set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();

    let mut next_id = 1u64;
    let mut call_ctrl =
        |ctrl: &mut UnixStream, request: Request| -> (serde_json::Value, Option<UnixStream>) {
            let id = next_id;
            next_id += 1;
            proto::write_frame(ctrl, &Envelope { id, request }, &[]).unwrap();
            loop {
                let (header, _payload, fd) = proto::read_frame_with_fd(ctrl)
                    .unwrap()
                    .expect("control EOF");
                match proto::decode::<HostFrame>(&header).unwrap() {
                    HostFrame::Reply {
                        id: got, ok, error, ..
                    } if got == id => {
                        assert!(error.is_none(), "control RPC failed: {error:?}");
                        return (
                            ok.unwrap_or(serde_json::Value::Null),
                            fd.map(UnixStream::from),
                        );
                    }
                    HostFrame::ScanDrops { .. } | HostFrame::Exit { .. } => continue,
                    other => panic!("unexpected control frame: {other:?}"),
                }
            }
        };

    // Handshake.
    let _ = call_ctrl(
        &mut ctrl,
        Request::Hello {
            protocol: PROTOCOL,
            build: "test".into(),
        },
    );

    let make_spawn = |id: &str, script: &str| SpawnRequest {
        session_id: id.to_owned(),
        place: Place::Task {
            cwd: repo.path().to_str().unwrap().to_owned(),
        },
        rows: 24,
        cols: 80,
        program: Some("/bin/sh".into()),
        args: Some(vec!["-c".into(), script.into()]),
        env: None,
        run_id: None,
        parent_session_id: None,
        child_launcher: None,
        child_title: None,
        token_hash_hex: None,
        isolation: None,
    };

    // Spawn Session A (floods continuously; we intentionally NEVER read from its data socket).
    let (_, data_a) = call_ctrl(
        &mut ctrl,
        Request::Spawn {
            request: make_spawn(
                "term-1-a",
                "while true; do printf 'STALL-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA\\n'; done",
            ),
        },
    );
    let mut stalled_socket = data_a.expect("Session A must receive SCM_RIGHTS fd");
    {
        use std::os::fd::AsRawFd;
        let small: libc::c_int = 4096;
        // SAFETY: valid socket fd and c_int buffer length.
        unsafe {
            libc::setsockopt(
                stalled_socket.as_raw_fd(),
                libc::SOL_SOCKET,
                libc::SO_RCVBUF,
                (&small as *const libc::c_int).cast(),
                std::mem::size_of::<libc::c_int>() as libc::socklen_t,
            );
        }
    }
    // Keep OutputFlow credit open in the background while never reading from
    // `stalled_socket`, so the host's Unix socket send buffer fills completely
    // and hits `SO_SNDTIMEO` (`WRITE_DEADLINE = 5s`).
    let _ack_feeder = std::thread::spawn(move || {
        for ack_id in 1u64..=40 {
            let _ = proto::write_frame(
                &mut stalled_socket,
                &SessionEnvelope {
                    id: ack_id,
                    request: SessionRequest::Ack { bytes: 65536 },
                },
                &[],
            );
            std::thread::sleep(Duration::from_millis(25));
        }
        // Keep the fd open (unread) past WRITE_DEADLINE.
        std::thread::sleep(Duration::from_secs(15));
    });

    // Spawn Session B (healthy interactive sibling).
    let (_, data_b) = call_ctrl(
        &mut ctrl,
        Request::Spawn {
            request: make_spawn(
                "term-2-b",
                "printf 'B-READY\\n'; while IFS= read -r line; do printf 'B-GOT:%s\\n' \"$line\"; done",
            ),
        },
    );
    let mut stream_b = data_b.expect("Session B must receive SCM_RIGHTS fd");
    stream_b
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut reader_b = BufReader::new(stream_b.try_clone().unwrap());

    // Wait for Session A to hit WRITE_DEADLINE (5s) and be detached by the host.
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut detached_a = false;
    while Instant::now() < deadline {
        let (val, _) = call_ctrl(&mut ctrl, Request::List);
        let list: Vec<TerminalListing> = serde_json::from_value(val).unwrap();
        let a = list.iter().find(|s| s.id == "term-1-a").unwrap();
        let b = list.iter().find(|s| s.id == "term-2-b").unwrap();
        assert!(
            !b.detached,
            "sibling session B must stay attached while session A stalls"
        );
        if a.detached {
            detached_a = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(
        detached_a,
        "stalled session A was not detached after WRITE_DEADLINE"
    );

    // Sibling Session B's data socket must still be live and interactive.
    proto::write_frame(
        &mut stream_b,
        &SessionEnvelope {
            id: 1,
            request: SessionRequest::Write,
        },
        b"still-alive\n",
    )
    .unwrap();
    let mut seen_b = String::new();
    let b_deadline = Instant::now() + Duration::from_secs(10);
    while !seen_b.contains("B-GOT:still-alive") {
        assert!(
            Instant::now() < b_deadline,
            "sibling session B stopped delivering output: {seen_b:?}"
        );
        let (h, payload) = proto::read_frame(&mut reader_b)
            .unwrap()
            .expect("sibling B data socket must not close");
        match proto::decode::<SessionHostFrame>(&h).unwrap() {
            SessionHostFrame::Output => {
                seen_b.push_str(&String::from_utf8_lossy(&payload));
            }
            SessionHostFrame::Reply { .. } => {}
            other => panic!("unexpected sibling frame: {other:?}"),
        }
    }

    // Clean up both sessions over the still-healthy control socket.
    let _ = call_ctrl(&mut ctrl, Request::StopAll);
}

/// AC3 (Lifecycle test): spawn, detach, reattach, and kill 50 sessions in
/// sequence with zero open FD leaks in both the app and host processes.
#[test]
fn fifty_sessions_spawn_detach_reattach_kill_with_zero_fd_leaks() {
    let dir = host_dir();
    let repo = repo();
    let app = App::new(dir.path());
    let _stop = Stop(app.state.clone());

    // Warm up one session so host process, logs, and control socket are live.
    let warmup = app.shell(repo.path(), "printf 'warm\\n'; read x");
    assert!(wait_for(Duration::from_secs(10), || app
        .text(&warmup)
        .contains("warm")));
    kill_session(&app.state, &warmup, KillOrigin::Unspecified).unwrap();
    std::thread::sleep(Duration::from_millis(200));

    let app_pid = std::process::id();
    let host_pid = app.state.host_pid().expect("host pid");
    let baseline_app_fds = count_open_fds(app_pid);
    let baseline_host_fds = count_open_fds(host_pid);

    for i in 0..50 {
        let marker = format!("iter-{i:02}");
        let id = app.shell(repo.path(), &format!("printf '{marker}\\n'; read x"));
        assert!(
            wait_for(Duration::from_secs(10), || app.text(&id).contains(&marker)),
            "iteration {i}: initial output missing"
        );
        assert!(
            waylode_lib::terminal::detach_session(&app.state, &id).unwrap(),
            "iteration {i}: detach returned false"
        );
        attach_session(&app.state, &id, 24, 80, app.sink()).unwrap();
        assert!(
            app.text(&id).contains(&marker),
            "iteration {i}: reattach replay missing"
        );
        kill_session(&app.state, &id, KillOrigin::Unspecified).unwrap();
    }

    assert!(list_sessions(&app.state).unwrap().is_empty());

    // Allow detached session threads to finish exiting and drop their streams.
    let settled = wait_for(Duration::from_secs(10), || {
        let app_fds = count_open_fds(app_pid);
        let host_fds = count_open_fds(host_pid);
        app_fds <= baseline_app_fds + 2 && host_fds <= baseline_host_fds + 2
    });
    let final_app_fds = count_open_fds(app_pid);
    let final_host_fds = count_open_fds(host_pid);
    assert!(
        settled,
        "FD leak after 50 sessions: app {baseline_app_fds} -> {final_app_fds}, host {baseline_host_fds} -> {final_host_fds}"
    );
}

/// AC4 (Reconnect test): killing the app connection closes all per-session
/// sockets cleanly in the host, and reattaching replays each session's ring.
#[test]
fn disconnect_closes_all_session_sockets_and_reattach_replays_ring() {
    let dir = host_dir();
    let repo = repo();
    let first = App::new(dir.path());

    let ids: Vec<String> = (0..3)
        .map(|i| {
            let id = first.shell(
                repo.path(),
                &format!("printf 'ring-session-{i}\\n'; read line; printf 'after-{i}-%s\\n' \"$line\"; read again"),
            );
            assert!(wait_for(Duration::from_secs(10), || first
                .text(&id)
                .contains(&format!("ring-session-{i}"))));
            id
        })
        .collect();

    let host_pid = first.state.host_pid().expect("host pid");
    let fds_while_attached = count_open_fds(host_pid);

    // Drop the app connection while leaving all 3 PTY sessions alive.
    waylode_lib::teardown::close_terminals(&first.state);
    drop(first);

    // On Linux, verify the host closed the control socket + all 3 per-session sockets.
    #[cfg(target_os = "linux")]
    {
        let closed = wait_for(Duration::from_secs(5), || {
            count_open_fds(host_pid) + 4 <= fds_while_attached
        });
        assert!(
            closed,
            "host did not close control + 3 session data sockets on disconnect: attached={fds_while_attached}, after={}",
            count_open_fds(host_pid)
        );
    }

    let next = App::new(dir.path());
    let _stop = Stop(next.state.clone());
    let listed = list_sessions(&next.state).unwrap();
    assert_eq!(listed.len(), 3, "{listed:?}");
    assert!(listed.iter().all(|s| s.detached));

    for (i, id) in ids.iter().enumerate() {
        attach_session(&next.state, id, 24, 80, next.sink()).unwrap();
        assert!(
            next.text(id).contains(&format!("ring-session-{i}")),
            "session {i} ring replay missing: {:?}",
            next.text(id)
        );
        write_to_session(&next.state, id, "ok\n").unwrap();
        assert!(
            wait_for(Duration::from_secs(10), || next
                .text(id)
                .contains(&format!("after-{i}-ok"))),
            "session {i} not interactive after reattach: {:?}",
            next.text(id)
        );
    }
}

/// AC5 (Compatibility test): a protocol-7 client discovers, inspects, and
/// stops sessions on a running protocol-6 host alongside its own protocol-7 host.
#[test]
fn protocol_seven_client_discovers_inspects_and_stops_protocol_six_host() {
    use std::os::unix::net::UnixListener;
    use waylode_lib::terminal::host::compat_v4::{self, Listing, TranscriptRead, TranscriptTail};
    use waylode_lib::terminal::host::legacy::LegacyStatus;

    let dir = host_dir();
    let v6_socket = dir.path().join(waylode_lib::terminal::host::socket_name(6));
    let listener = UnixListener::bind(&v6_socket).unwrap();
    let killed = Arc::new(Mutex::new(Vec::<String>::new()));
    let killed_srv = killed.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let Ok(mut stream) = stream else { return };
            while let Ok(Some((header, _))) = compat_v4::read_frame(&mut stream) {
                let req: serde_json::Value = serde_json::from_slice(&header).unwrap();
                let id = req["id"].as_u64().unwrap();
                let ok = match req["op"].as_str().unwrap() {
                    "hello" => serde_json::json!({
                        "protocol": 6,
                        "build": "0.9.6",
                        "pid": 6060,
                        "sessions": 1
                    }),
                    "list" => serde_json::json!([Listing {
                        id: "term-v6-live".into(),
                        shell: "sh".into(),
                        cwd: "/work".into(),
                        repo: "/work".into(),
                        launcher: None,
                        run_id: None,
                        detached: true,
                        ending: false,
                        parent_session_id: None,
                        title: Some("legacy-v6".into()),
                        quiet_ms: Some(5),
                    }]),
                    "transcript" => serde_json::to_value(TranscriptRead::Found(TranscriptTail {
                        data_b64: STANDARD.encode(b"hello-from-v6"),
                        bytes: 13,
                        retained: 13,
                        total_bytes: 13,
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
                    }))
                    .unwrap(),
                    "kill" => {
                        if let Some(session) = req["session"].as_str() {
                            killed_srv.lock().unwrap().push(session.to_owned());
                        }
                        serde_json::Value::Null
                    }
                    _ => serde_json::Value::Null,
                };
                let reply = compat_v4::HostFrame::Reply {
                    id,
                    ok: Some(ok),
                    error: None,
                };
                if compat_v4::write_frame(&mut stream, &reply, b"").is_err() {
                    break;
                }
            }
        }
    });

    let app = App::new(dir.path());
    let _stop = Stop(app.state.clone());
    app.state.connect_host().unwrap();

    let legacy = app.state.legacy_hosts();
    assert_eq!(legacy.len(), 1, "{legacy:?}");
    assert_eq!(legacy[0].protocol, 6);
    assert!(
        matches!(
            &legacy[0].status,
            LegacyStatus::Listed { info, sessions }
                if info.protocol == 6 && sessions.len() == 1 && sessions[0].id == "term-v6-live"
        ),
        "{:?}",
        legacy[0].status
    );

    let waylode_lib::terminal::TranscriptRead::Found(tail) = app
        .state
        .legacy_transcript(6, "term-v6-live", 4096, false)
        .unwrap()
    else {
        panic!("expected transcript from protocol-6 host");
    };
    assert_eq!(STANDARD.decode(&tail.data_b64).unwrap(), b"hello-from-v6");

    app.state.legacy_kill(6, "term-v6-live").unwrap();
    assert_eq!(*killed.lock().unwrap(), vec!["term-v6-live".to_string()]);
}
