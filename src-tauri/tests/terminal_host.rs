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

fn open_fd_count(pid: Option<u32>) -> Option<usize> {
    #[cfg(target_os = "linux")]
    {
        let path = match pid {
            Some(p) => PathBuf::from(format!("/proc/{p}/fd")),
            None => PathBuf::from("/proc/self/fd"),
        };
        std::fs::read_dir(path).ok().map(|it| it.count())
    }
    #[cfg(target_os = "macos")]
    {
        if pid.is_some() {
            return None;
        }
        std::fs::read_dir("/dev/fd").ok().map(|it| it.count())
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = pid;
        None
    }
}

/// Fault-injection test: stop reading on one session's data socket for longer
/// than `WRITE_DEADLINE` (5 s) and verify that ONLY that session detaches while
/// a sibling session keeps streaming output and accepting `Request::Write`
/// keystrokes over the control socket.
#[test]
fn wedged_session_data_socket_detaches_only_that_session_while_siblings_keep_working() {
    use std::os::unix::net::UnixStream;
    use waylode_lib::terminal::host::proto::{self, Envelope, HostFrame, Request, PROTOCOL};
    use waylode_lib::terminal::host::server::WRITE_DEADLINE;
    use waylode_lib::terminal::{Place, SpawnRequest};

    let dir = host_dir();
    let repo = repo();

    // Start the real `waylode-ptyd` binary via `App`, then disconnect so our
    // protocol-8 control socket can connect directly and fault-inject one data FD.
    {
        let bootstrap = TerminalSessions::with_host(HostConfig {
            dir: dir.path().to_path_buf(),
            binary: Some(host_binary()),
            idle_exit: Some(Duration::from_secs(30)),
            log_dir: Some(dir.path().join("logs")),
        });
        bootstrap.connect_host().unwrap();
        waylode_lib::teardown::close_terminals(&bootstrap);
    }

    let sock_path = dir
        .path()
        .join(waylode_lib::terminal::host::socket_name(PROTOCOL));
    let mut ctrl = UnixStream::connect(&sock_path).unwrap();
    ctrl.set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    ctrl.set_write_timeout(Some(Duration::from_secs(10)))
        .unwrap();

    let mut next_id = 1u64;
    let mut call =
        |req: Request, payload: &[u8]| -> (serde_json::Value, Option<std::os::fd::OwnedFd>) {
            let id = next_id;
            next_id += 1;
            proto::write_frame(&mut ctrl, &Envelope { id, request: req }, payload).unwrap();
            loop {
                let (hdr, _, fd) = proto::read_frame_with_fd(&ctrl).unwrap().unwrap();
                let frame: HostFrame = proto::decode(&hdr).unwrap();
                if let HostFrame::Reply {
                    id: reply_id,
                    ok,
                    error,
                } = frame
                {
                    assert_eq!(reply_id, id);
                    assert!(error.is_none(), "unexpected host error: {error:?}");
                    return (ok.unwrap_or(serde_json::Value::Null), fd);
                }
            }
        };

    let (hello, hello_fd) = call(
        Request::Hello {
            protocol: PROTOCOL,
            build: "test".into(),
        },
        &[],
    );
    assert_eq!(hello["protocol"], PROTOCOL);
    assert!(hello_fd.is_none());

    let repo_str = repo.path().to_str().unwrap().to_string();
    // Session A: floods 8 MiB to saturate both the 256 KiB socket buffer and the
    // 64-frame writer queue while we intentionally never read its data FD.
    let (wedged_ok, wedged_fd) = call(
        Request::Spawn {
            request: SpawnRequest {
                session_id: "term-1-101".into(),
                place: Place::Repo {
                    repo_path: repo_str.clone(),
                    start_dir: None,
                },
                rows: 24,
                cols: 80,
                program: Some("/bin/sh".into()),
                args: Some(vec![
                    "-c".into(),
                    "dd if=/dev/zero bs=4096 count=2048 2>/dev/null | tr '\\0' 'A'; read x".into(),
                ]),
                env: None,
                run_id: None,
                parent_session_id: None,
                child_launcher: None,
                child_title: None,
                token_hash_hex: None,
                isolation: None,
            },
        },
        &[],
    );
    let wedged_id = wedged_ok["spawned"]["id"].as_str().unwrap().to_string();
    // Keep `_wedged_fd` open and unread so the kernel does not return EPIPE;
    // the host must hit `WRITE_DEADLINE` (5 s) on this session's data socket.
    let _wedged_fd = wedged_fd.expect("spawn must pass a data socket FD via SCM_RIGHTS");

    // Session B: healthy sibling whose data socket we drain continuously.
    let (healthy_ok, healthy_fd) = call(
        Request::Spawn {
            request: SpawnRequest {
                session_id: "term-1-102".into(),
                place: Place::Repo {
                    repo_path: repo_str,
                    start_dir: None,
                },
                rows: 24,
                cols: 80,
                program: Some("/bin/sh".into()),
                args: Some(vec![
                    "-c".into(),
                    "printf 'SIBLING-READY\\n'; while read line; do printf 'ECHO-%s\\n' \"$line\"; done".into(),
                ]),
                env: None,
                run_id: None,
                parent_session_id: None,
                child_launcher: None,
                child_title: None,
                token_hash_hex: None,
                isolation: None,
            },
        },
        &[],
    );
    let healthy_id = healthy_ok["spawned"]["id"].as_str().unwrap().to_string();
    let mut healthy_stream =
        UnixStream::from(healthy_fd.expect("sibling spawn must pass a data socket FD"));
    let healthy_text = Arc::new(Mutex::new(String::new()));
    let reader_text = healthy_text.clone();
    std::thread::spawn(move || {
        while let Ok(Some((hdr, payload))) = proto::read_frame(&mut healthy_stream) {
            if let Ok(HostFrame::Output { .. }) = proto::decode::<HostFrame>(&hdr) {
                reader_text
                    .lock()
                    .unwrap()
                    .push_str(&String::from_utf8_lossy(&payload));
            }
        }
    });

    assert!(
        wait_for(Duration::from_secs(10), || {
            healthy_text.lock().unwrap().contains("SIBLING-READY")
        }),
        "sibling never became ready"
    );

    // Keep sending keystrokes to the healthy sibling throughout the > 5 s
    // WRITE_DEADLINE window while the wedged session's data socket is completely unread.
    let deadline_end = Instant::now() + WRITE_DEADLINE + Duration::from_secs(2);
    let mut seq = 0u32;
    while Instant::now() < deadline_end {
        seq += 1;
        let marker = format!("ping-{seq}");
        let (_, _) = call(
            Request::Write {
                session: healthy_id.clone(),
            },
            format!("{marker}\n").as_bytes(),
        );
        let expected = format!("ECHO-{marker}");
        assert!(
            wait_for(Duration::from_secs(5), || {
                healthy_text.lock().unwrap().contains(&expected)
            }),
            "sibling stopped streaming while wedged tab stalled: {:?}",
            healthy_text.lock().unwrap()
        );
        std::thread::sleep(Duration::from_millis(500));
    }

    // Verify ONLY the wedged session detached while the sibling remains attached.
    let mut wedged_detached = false;
    let mut healthy_attached = false;
    let check_deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < check_deadline {
        let (list_ok, _) = call(Request::List, &[]);
        let items = list_ok.as_array().unwrap();
        wedged_detached = items
            .iter()
            .find(|s| s["id"] == wedged_id)
            .is_some_and(|s| s["detached"] == true);
        healthy_attached = items
            .iter()
            .find(|s| s["id"] == healthy_id)
            .is_some_and(|s| s["detached"] == false);
        if wedged_detached && healthy_attached {
            break;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    assert!(
        wedged_detached,
        "wedged session should have detached after WRITE_DEADLINE"
    );
    assert!(
        healthy_attached,
        "healthy sibling session must remain attached after wedged session timed out"
    );

    // Confirm sibling still accepts keystrokes and streams output after the detach.
    let (_, _) = call(
        Request::Write {
            session: healthy_id.clone(),
        },
        b"after-detach\n",
    );
    assert!(wait_for(Duration::from_secs(5), || {
        healthy_text.lock().unwrap().contains("ECHO-after-detach")
    }));

    let (_, _) = call(Request::StopAll, &[]);
}

/// Latency test: heavy 64 KiB output bursts across multiple visible sessions
/// must not delay `Request::Write` replies on the control socket.
#[test]
fn heavy_output_bursts_on_visible_sessions_do_not_delay_control_write_replies() {
    let dir = host_dir();
    let repo = repo();
    let app = App::new(dir.path());
    let _stop = Stop(app.state.clone());

    let stop_file = dir.path().join("stop-flood");
    let flood_script = format!(
        "while [ ! -e '{}' ]; do dd if=/dev/zero bs=65536 count=8 2>/dev/null | tr '\\0' 'B'; done",
        stop_file.display()
    );

    let mut noisy = Vec::new();
    for _ in 0..3 {
        noisy.push(app.shell(repo.path(), &flood_script));
    }
    let interactive = app.shell(
        repo.path(),
        "printf 'INTERACTIVE-READY\\n'; while read line; do printf 'ACK-%s\\n' \"$line\"; done",
    );

    assert!(wait_for(Duration::from_secs(10), || {
        app.text(&interactive).contains("INTERACTIVE-READY")
    }));
    // Wait until all 3 noisy sessions are actively streaming output.
    assert!(wait_for(Duration::from_secs(10), || {
        let out = app.output.lock().unwrap();
        let noisy_bytes: usize = out
            .iter()
            .filter(|(id, _)| noisy.contains(id))
            .map(|(_, b)| b.len())
            .sum();
        noisy_bytes >= 256 * 1024
    }));

    let mut latencies = Vec::with_capacity(20);
    for i in 0..20 {
        let started = Instant::now();
        write_to_session(&app.state, &interactive, &format!("k{i}\n")).unwrap();
        latencies.push(started.elapsed());
        std::thread::sleep(Duration::from_millis(15));
    }

    std::fs::write(&stop_file, b"").unwrap();
    assert!(wait_for(Duration::from_secs(10), || {
        app.text(&interactive).contains("ACK-k19")
    }));

    latencies.sort();
    let median = latencies[latencies.len() / 2];
    let max = *latencies.last().unwrap();
    assert!(
        median < Duration::from_millis(250),
        "Request::Write median latency too high under output flood: median={median:?}, max={max:?}"
    );
    assert!(
        max < Duration::from_secs(2),
        "Request::Write max latency too high under output flood: median={median:?}, max={max:?}"
    );

    for id in noisy {
        let _ = kill_session(&app.state, &id, KillOrigin::Unspecified);
    }
    kill_session(&app.state, &interactive, KillOrigin::Unspecified).unwrap();
}

/// Leak test: 500 rapid `Attach` + `Detach` cycles produce zero net growth in
/// open file descriptors in both `waylode-ptyd` and the app process.
///
/// Runs the app half in a dedicated child test process so concurrent tests in
/// the parent runner cannot add noise to `/proc/self/fd`.
#[test]
fn five_hundred_attach_detach_cycles_leak_zero_file_descriptors() {
    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "fd_leak_child_app",
            "--ignored",
            "--nocapture",
            "--test-threads=1",
        ])
        .env(CHILD_ENV, "1")
        .output_locked()
        .expect("failed to launch isolated fd_leak_child_app");
    assert!(
        output.status.success(),
        "fd_leak_child_app failed ({:?}):\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
}

#[test]
#[ignore = "run only as the isolated child process of the FD leak test"]
fn fd_leak_child_app() {
    if std::env::var_os(CHILD_ENV).is_none() {
        return;
    }
    let dir = host_dir();
    let repo = repo();
    let app = App::new(dir.path());
    let _stop = Stop(app.state.clone());

    let id = app.shell(repo.path(), "printf 'FD-READY\\n'; read x");
    assert!(wait_for(Duration::from_secs(10), || {
        app.text(&id).contains("FD-READY")
    }));
    let host_pid = app.state.host_pid().expect("host pid must be known");

    // Warm up a few cycles so lazy thread pools/allocations settle.
    for _ in 0..5 {
        assert!(waylode_lib::terminal::detach_session(&app.state, &id).unwrap());
        attach_session(&app.state, &id, 24, 80, app.sink()).unwrap();
    }
    std::thread::sleep(Duration::from_millis(200));

    let baseline_app = open_fd_count(None);
    let baseline_host = open_fd_count(Some(host_pid));

    for _ in 0..500 {
        assert!(waylode_lib::terminal::detach_session(&app.state, &id).unwrap());
        attach_session(&app.state, &id, 24, 80, app.sink()).unwrap();
    }

    if let Some(base_app) = baseline_app {
        assert!(
            wait_for(Duration::from_secs(5), || {
                open_fd_count(None).is_some_and(|now| now <= base_app)
            }),
            "app FD count grew after 500 attach/detach cycles: baseline={base_app}, now={:?}",
            open_fd_count(None)
        );
    }
    if let Some(base_host) = baseline_host {
        assert!(
            wait_for(Duration::from_secs(5), || {
                open_fd_count(Some(host_pid)).is_some_and(|now| now <= base_host)
            }),
            "waylode-ptyd FD count grew after 500 attach/detach cycles: baseline={base_host}, now={:?}",
            open_fd_count(Some(host_pid))
        );
    }

    kill_session(&app.state, &id, KillOrigin::Unspecified).unwrap();
}

/// Replay ordering test: `Attach` delivers any ring-overflow loss notice and
/// the full ordered replay on the newly attached data socket before live output
/// resumes.
#[test]
fn attach_replays_loss_notice_and_ordered_output_before_live_output() {
    let dir = host_dir();
    let repo = repo();
    let app = App::new(dir.path());
    let _stop = Stop(app.state.clone());

    let go_overflow = dir.path().join("go-overflow");
    let overflow_done = dir.path().join("overflow-done");
    let go_live = dir.path().join("go-live");
    let script = format!(
        "printf 'INIT-READY\\n'; \
         while [ ! -e '{}' ]; do sleep 0.02; done; \
         dd if=/dev/zero bs=4096 count=160 2>/dev/null | tr '\\0' 'X'; \
         printf '\\nORDER-1\\nORDER-2\\nORDER-3\\n'; \
         : > '{}'; \
         while [ ! -e '{}' ]; do sleep 0.02; done; \
         printf 'LIVE-AFTER-REPLAY\\n'; read x",
        go_overflow.display(),
        overflow_done.display(),
        go_live.display(),
    );
    let id = app.shell(repo.path(), &script);
    assert!(wait_for(Duration::from_secs(10), || {
        app.text(&id).contains("INIT-READY")
    }));

    assert!(waylode_lib::terminal::detach_session(&app.state, &id).unwrap());
    app.output.lock().unwrap().clear();
    app.losses.lock().unwrap().clear();

    std::fs::write(&go_overflow, b"").unwrap();
    assert!(
        wait_for(Duration::from_secs(15), || overflow_done.exists()),
        "detached shell never finished printing overflow"
    );
    std::thread::sleep(Duration::from_millis(100));

    attach_session(&app.state, &id, 24, 80, app.sink()).unwrap();

    // Immediately after attach returns, loss notice and ordered replay must be delivered.
    assert!(
        !app.losses.lock().unwrap().is_empty(),
        "expected a terminal-loss notice after ring overflow while detached"
    );
    let replayed = app.text(&id);
    let p1 = replayed.find("ORDER-1").expect("missing ORDER-1");
    let p2 = replayed.find("ORDER-2").expect("missing ORDER-2");
    let p3 = replayed.find("ORDER-3").expect("missing ORDER-3");
    assert!(p1 < p2 && p2 < p3, "replay out of order: {replayed:?}");
    assert!(
        !replayed.contains("LIVE-AFTER-REPLAY"),
        "live output arrived before trigger"
    );

    // Trigger live output and confirm it arrives strictly after replay.
    std::fs::write(&go_live, b"").unwrap();
    assert!(wait_for(Duration::from_secs(10), || {
        app.text(&id).contains("LIVE-AFTER-REPLAY")
    }));
    let full = app.text(&id);
    assert!(
        full.find("ORDER-3").unwrap() < full.find("LIVE-AFTER-REPLAY").unwrap(),
        "live output must follow replay"
    );

    kill_session(&app.state, &id, KillOrigin::Unspecified).unwrap();
}
