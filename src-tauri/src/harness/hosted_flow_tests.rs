// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A hosted `manvi serve` end to end against a fake that speaks Manvi's socket
//! protocol: starting one, recording whose it is, adopting it from a later
//! connection, refusing one that is not ours, and leaving or stopping its runs
//! at a quit. The fake runs in this process, so it answers with this process's
//! pid — which is also what lets the tests prove a replacement is refused
//! rather than signalled when the "server" is the test itself.

use super::*;
use serde_json::{json, Value};
use std::io::BufRead;
use std::os::unix::net::UnixListener;

/// A short, canonical directory: `sun_path` is ~100 bytes and the temp
/// directory is a symlink on macOS.
fn short_dir() -> tempfile::TempDir {
    let base = std::env::temp_dir().canonicalize().unwrap();
    tempfile::Builder::new()
        .prefix("ph")
        .tempdir_in(base)
        .unwrap()
}

/// What the fake has been asked, and how it answers.
struct Shared {
    owner: String,
    /// The process the fake says it is: this one, unless a test stands a real
    /// child in for the started server.
    process_id: u32,
    controller: AtomicBool,
    jobs: Mutex<Vec<(String, String)>>,
    ops: Mutex<Vec<String>>,
    /// An op the server does not advertise in `hello`, for a server this build
    /// cannot use.
    unadvertised: Mutex<Option<&'static str>>,
    /// Runs that go on when they are told to stop.
    stubborn: Mutex<Vec<String>>,
}

impl Shared {
    fn saw(&self, op: &str) -> usize {
        relock(&self.ops).iter().filter(|seen| *seen == op).count()
    }

    fn reply(&self, op: &str) -> Result<Value, (&'static str, &'static str)> {
        let controller = self.controller.load(Ordering::Acquire);
        if !controller && op != "serve.status" && op != "serve.takeover" {
            return Err(("E_CONTROLLER_BUSY", "another client controls this server"));
        }
        Ok(match op {
            "serve.status" => json!({
                "protocol": 1,
                "owner_id": self.owner,
                "process_id": self.process_id,
                "controller": controller,
                "jobs": relock(&self.jobs).iter().map(|(id, phase)| json!({
                    "id": id, "owner_id": self.owner, "session_id": "s", "process_id": 0,
                    "phase": phase, "activated": true
                })).collect::<Vec<_>>(),
                "idle_exit_ms": 300000
            }),
            "hello" => {
                let missing = *relock(&self.unadvertised);
                let ops: Vec<&str> = [
                    "hello",
                    "serve.status",
                    "serve.stop_all",
                    "serve.takeover",
                    "work.runs.managed.stop",
                    "work.enhancements.generate",
                    "work.enhancements.configuration",
                    "work.verify.task",
                ]
                .into_iter()
                .filter(|op| Some(*op) != missing)
                .collect();
                json!({
                    "protocol": 1, "ops": ops, "posture": "host",
                    "withholds_provider_credentials": true,
                    "withheld_provider_env": ["ANTHROPIC_API_KEY"]
                })
            }
            "serve.stop_all" => {
                let pending = relock(&self.stubborn).clone();
                let mut jobs = relock(&self.jobs);
                let stopped: Vec<String> = jobs
                    .extract_if(.., |(id, _)| !pending.contains(id))
                    .map(|(id, _)| id)
                    .collect();
                json!({"stopped": stopped, "pending": pending})
            }
            _ => json!({"ok": true}),
        })
    }
}

struct FakeServer {
    shared: Arc<Shared>,
    socket: PathBuf,
    stop: Arc<AtomicBool>,
}

impl FakeServer {
    fn start(socket: &Path, jobs: &[(&str, &str)], controller: bool) -> Self {
        Self::start_as(socket, jobs, controller, std::process::id())
    }

    /// A fake that answers as process `pid`.
    fn start_as(socket: &Path, jobs: &[(&str, &str)], controller: bool, pid: u32) -> Self {
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let shared = Arc::new(Shared {
            owner: format!("manvi-{pid}-{stamp}-abc123"),
            process_id: pid,
            controller: AtomicBool::new(controller),
            jobs: Mutex::new(
                jobs.iter()
                    .map(|(id, phase)| (id.to_string(), phase.to_string()))
                    .collect(),
            ),
            ops: Mutex::new(Vec::new()),
            unadvertised: Mutex::new(None),
            stubborn: Mutex::new(Vec::new()),
        });
        let listener = UnixListener::bind(socket).unwrap();
        listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let (accepting, flag) = (shared.clone(), stop.clone());
        thread::spawn(move || {
            while !flag.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        stream.set_nonblocking(false).unwrap();
                        let shared = accepting.clone();
                        thread::spawn(move || serve_connection(stream, shared));
                    }
                    Err(_) => thread::sleep(Duration::from_millis(10)),
                }
            }
        });
        Self {
            shared,
            socket: socket.to_path_buf(),
            stop,
        }
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let _ = std::fs::remove_file(&self.socket);
    }
}

fn serve_connection(stream: std::os::unix::net::UnixStream, shared: Arc<Shared>) {
    let mut writer = stream.try_clone().unwrap();
    for line in std::io::BufReader::new(stream)
        .lines()
        .map_while(Result::ok)
    {
        let request: Value = serde_json::from_str(&line).unwrap();
        let (id, op) = (
            request["id"].clone(),
            request["op"].as_str().unwrap().to_string(),
        );
        relock(&shared.ops).push(op.clone());
        let answer = match shared.reply(&op) {
            Ok(result) => json!({"id": id, "ok": true, "result": result}),
            Err((code, message)) => json!({
                "id": id, "ok": false,
                "error": {"code": code, "message": message, "retryable": true}
            }),
        };
        if writeln!(writer, "{answer}").is_err() {
            return;
        }
    }
}

/// A plan whose launcher starts the fake at the plan's socket, or panics when
/// the test says nothing may be started.
fn plan_in(dir: &Path, launches: Option<Arc<Mutex<Option<FakeServer>>>>) -> hosted::HostPlan {
    let paths = hosted::HostPaths::under(&dir.join("h"));
    let launch: hosted::Launcher = match launches {
        Some(started) => Arc::new(move |_command, paths: &hosted::HostPaths| {
            *relock(&started) = Some(FakeServer::start(&paths.socket, &[], true));
            // The fake answers as this process, so this is the process the
            // started server must turn out to be.
            Ok(hosted::Launched {
                exited: Arc::new(AtomicBool::new(false)),
                pid: std::process::id(),
                start_us: 0,
            })
        }),
        None => Arc::new(|_, _| panic!("nothing may be started in this test")),
    };
    hosted::HostPlan {
        paths,
        launch,
        default_use: None,
    }
}

/// Resets what a quit chose and what was last observed, whatever the test did.
struct Reset;
impl Drop for Reset {
    fn drop(&mut self) {
        hosted::reset_exit_choice();
        hosted::observe(hosted::Observed::Untried);
        hosted::forget_interrupted();
    }
}

/// The origin of a server that may be used.
fn from_outside() -> hosted::Origin {
    hosted::Origin {
        program: "/bin/sh".into(),
        handed: vec!["/usr/bin".into(), "/bin".into()],
    }
}

/// Writes the record GitPulse leaves when it starts a server.
fn record_for(plan: &hosted::HostPlan, shared: &Shared, profile: &Path, selection: &str) {
    plan.paths.prepare().unwrap();
    hosted::write_record(
        &plan.paths,
        &hosted::Record {
            version: 1,
            socket: plan.paths.socket.display().to_string(),
            owner_id: shared.owner.clone(),
            process_id: std::process::id(),
            protocol: 1,
            selection: selection.to_string(),
            profile: profile.display().to_string(),
            restart: false,
            key_changed: false,
            start_us: 0,
            origin: Some(from_outside()),
        },
    )
    .unwrap();
}

fn connection(
    dir: &Path,
    plan: hosted::HostPlan,
    selection: Option<ModelSelection>,
) -> (ProfileConnection, PathBuf) {
    let profile = dir.join("profile.sqlite");
    let connection =
        ProfileConnection::new_hosting(profile.clone(), selection, Some(plan)).unwrap();
    (connection, profile)
}

#[test]
fn a_server_is_started_recorded_and_adopted_by_the_next_connection() {
    let serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let started = Arc::new(Mutex::new(None));
    let plan = plan_in(dir.path(), Some(started.clone()));
    let (first, profile) = connection(dir.path(), plan.clone(), None);

    // The binary only has to exist for the capability probe, which a hosted
    // server's own fake answers for through this script.
    let binary = dir.path().join("manvi");
    std::fs::write(
        &binary,
        "#!/bin/sh\necho 'manvi serve --listen /abs/serve.sock'\n",
    )
    .unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    let _binary = bind_test_binary(&serial, binary.to_str().unwrap());

    first
        .call("work.runs.managed.stop", json!({"id": "run-1"}))
        .unwrap();
    assert_eq!(hosted::observed(), hosted::Observed::Hosted);
    let server = relock(&started).take().expect("the launcher ran");
    assert!(hosted::is_private(&plan.paths.dir));
    let record = hosted::read_record(&plan.paths).unwrap().unwrap();
    assert_eq!(record.owner_id, server.shared.owner);
    assert_eq!(record.profile, profile.display().to_string());
    assert_eq!(record.selection, "default");

    // A quit that leaves the runs: disconnects, never stops.
    assert!(first.shutdown());
    assert_eq!(server.shared.saw("serve.stop_all"), 0);
    assert_eq!(server.shared.saw("serve.takeover"), 0);

    // The next launch finds the same server and does not start another.
    relock(&server.shared.jobs).push(("run-1".into(), "running".into()));
    let (second, _) = connection(dir.path(), plan_in(dir.path(), None), None);
    match second.hosted_view() {
        hosted::View::Live { jobs, complete, .. } => {
            assert!(complete);
            assert_eq!(jobs, vec![("run-1".to_string(), "running".to_string())]);
        }
        other => panic!("expected the server to be adopted, got {other:?}"),
    }
    // The adopted connection drives the run it found.
    second
        .call("work.runs.managed.stop", json!({"id": "run-1"}))
        .unwrap();
    assert_eq!(hosted::observed(), hosted::Observed::Hosted);
    assert!(second.shutdown());
}

#[test]
fn a_quit_that_stops_the_runs_asks_for_them_to_end_and_one_that_leaves_does_not() {
    let serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    plan.paths.prepare().unwrap();
    let server = FakeServer::start(
        &plan.paths.socket,
        &[("a", "running"), ("b", "running")],
        true,
    );
    let (connection, profile) = connection(dir.path(), plan.clone(), None);
    record_for(&plan, &server.shared, &profile, "default");
    let _ = &serial;

    connection
        .call("work.runs.managed.stop", json!({"id": "a"}))
        .unwrap();
    hosted::set_exit_choice(hosted::ExitChoice::Leave);
    settle_hosted_for_exit();
    assert_eq!(
        server.shared.saw("serve.stop_all"),
        0,
        "leaving must not stop anything"
    );
    assert_eq!(relock(&server.shared.jobs).len(), 2);

    let (connection, _) = self::connection(dir.path(), plan, None);
    connection
        .call("work.runs.managed.stop", json!({"id": "a"}))
        .unwrap();
    hosted::set_exit_choice(hosted::ExitChoice::Stop);
    assert!(connection.shutdown());
    assert_eq!(server.shared.saw("serve.stop_all"), 1);
    assert!(relock(&server.shared.jobs).is_empty());
}

#[test]
fn a_server_that_answers_for_another_owner_is_refused_and_nothing_is_started() {
    let _serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    plan.paths.prepare().unwrap();
    let server = FakeServer::start(&plan.paths.socket, &[("a", "running")], true);
    let (connection, profile) = connection(dir.path(), plan.clone(), None);
    record_for(&plan, &server.shared, &profile, "default");
    // GitPulse started a different server than the one now answering.
    let mut record = hosted::read_record(&plan.paths).unwrap().unwrap();
    record.owner_id = format!("manvi-{}-1-def456", std::process::id());
    hosted::write_record(&plan.paths, &record).unwrap();

    match connection.hosted_view() {
        hosted::View::Unknown(why) => {
            assert!(why.contains("was not adopted"), "{why}");
            assert!(why.contains(&server.shared.owner), "{why}");
            assert!(why.contains("def456"), "{why}");
        }
        other => panic!("a foreign owner was adopted: {other:?}"),
    }
    // Started work would be a second Manvi on one profile.
    let error = connection
        .call("work.runs.managed.stop", json!({"id": "a"}))
        .unwrap_err();
    assert!(matches!(error, HarnessError::Unavailable(_)), "{error:?}");
    assert!(matches!(hosted::observed(), hosted::Observed::Blocked(_)));
    assert_eq!(server.shared.saw("work.runs.managed.stop"), 0);
}

#[test]
fn a_server_with_no_record_or_for_another_profile_is_not_adopted() {
    let _serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    plan.paths.prepare().unwrap();
    let server = FakeServer::start(&plan.paths.socket, &[], true);
    let (connection, profile) = connection(dir.path(), plan.clone(), None);

    match connection.hosted_view() {
        hosted::View::Unknown(why) => assert!(why.contains("no record"), "{why}"),
        other => panic!("an unrecorded server was adopted: {other:?}"),
    }

    record_for(
        &plan,
        &server.shared,
        &dir.path().join("another.sqlite"),
        "default",
    );
    match connection.hosted_view() {
        hosted::View::Unknown(why) => {
            assert!(why.contains("not this profile"), "{why}");
            assert!(why.contains("another.sqlite"), "{why}");
        }
        other => panic!("another profile's server was adopted: {other:?}"),
    }

    record_for(&plan, &server.shared, &profile, "default");
    assert!(matches!(
        connection.hosted_view(),
        hosted::View::Live { .. }
    ));
}

#[test]
fn a_socket_nobody_answers_on_is_gone_and_a_file_that_is_not_a_socket_is_not() {
    let _serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    plan.paths.prepare().unwrap();
    let (connection, _) = connection(dir.path(), plan.clone(), None);

    assert_eq!(connection.hosted_view(), hosted::View::Gone);

    // A socket file whose server was killed: still nothing to adopt.
    crate::test_support::dead_socket(&plan.paths.socket);
    assert_eq!(connection.hosted_view(), hosted::View::Gone);

    // Something else at the path is never removed and never read as "gone".
    std::fs::remove_file(&plan.paths.socket).unwrap();
    std::fs::write(&plan.paths.socket, "not a socket").unwrap();
    match connection.hosted_view() {
        hosted::View::Unknown(why) => assert!(why.contains("not a socket"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert!(plan.paths.socket.exists());
}

#[test]
fn another_controller_is_waited_for_but_never_taken_over() {
    let _serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    plan.paths.prepare().unwrap();
    let server = FakeServer::start(&plan.paths.socket, &[("a", "running")], false);
    let (connection, profile) = connection(dir.path(), plan.clone(), None);
    record_for(&plan, &server.shared, &profile, "default");

    match connection.hosted_view() {
        hosted::View::Unknown(why) => assert!(why.contains("another client controls"), "{why}"),
        other => panic!("{other:?}"),
    }
    assert_eq!(server.shared.saw("serve.takeover"), 0);
    assert!(
        server.shared.saw("serve.status") >= 2,
        "it should have retried"
    );
}

#[test]
fn a_manvi_that_cannot_serve_on_a_socket_runs_as_the_stdio_child_and_says_why() {
    use std::os::unix::fs::PermissionsExt;
    let serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let binary = dir.path().join("old-manvi");
    // Its usage predates `--listen`, and it serves stdio like any Manvi.
    let script = r#"#!/bin/sh
if [ "$1" = "serve" ] && [ "$2" = "--help" ]; then
  echo "manvi serve [--posture host|devcouncil] [--workbench-db /absolute/profile.sqlite]"
  exit 0
fi
while IFS= read -r line; do
  id=$(printf '%s' "$line" | sed -n 's/^{"id":"\([0-9]*\)".*/\1/p')
  case "$line" in
    *'"op":"hello"'*) result='{"protocol":1,"ops":["hello","work.enhancements.configuration"],"posture":"host"}' ;;
    *) result='{"ok":true,"model":"fixture-model"}' ;;
  esac
  printf '{"id":"%s","ok":true,"result":%s}\n' "$id" "$result"
done
"#;
    std::fs::write(&binary, script).unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    let _binary = bind_test_binary(&serial, binary.to_str().unwrap());
    let plan = plan_in(dir.path(), None);
    let (connection, _) = connection(dir.path(), plan.clone(), None);

    let answer = connection
        .call("work.enhancements.configuration", json!({}))
        .unwrap();
    assert_eq!(answer["model"], "fixture-model");
    assert!(
        relock(&connection.slot)
            .sidecar
            .as_ref()
            .unwrap()
            .child()
            .lock()
            .is_ok(),
        "the worker should be the stdio child"
    );
    let observed = hosted::observed();
    let hosted::Observed::FellBack(why) = &observed else {
        panic!("expected a fallback, got {observed:?}");
    };
    assert!(why.contains("cannot serve on a socket"), "{why}");
    let account = hosted::describe(true, &observed, None);
    assert!(!account.hosted);
    assert!(account.requested);
    assert!(
        account
            .detail
            .starts_with("Managed agent runs end when GitPulse quits: the installed Manvi"),
        "detail did not start with the managed-agent sentence"
    );
    assert!(!plan.paths.socket.exists(), "nothing was started to listen");
    assert!(connection.shutdown());
}

#[test]
fn a_model_that_changed_waits_for_the_runs_that_keep_the_server_and_never_signals_a_process_it_is()
{
    let _serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    plan.paths.prepare().unwrap();
    let server = FakeServer::start(&plan.paths.socket, &[("a", "running")], true);
    let selection = ModelSelection::Local {
        base_url: "http://127.0.0.1:1".into(),
        model: "other".into(),
    };
    let (connection, profile) = connection(dir.path(), plan.clone(), Some(selection));
    // The server was started with the default model.
    record_for(&plan, &server.shared, &profile, "default");

    // What does not depend on the model goes on working, with the runs.
    connection
        .call("work.runs.managed.stop", json!({"id": "a"}))
        .unwrap();
    let error = connection
        .call("work.enhancements.generate", json!({}))
        .unwrap_err();
    match error {
        HarnessError::Refused(WireError { code, message, .. }) => {
            assert_eq!(code, "model_pending");
            assert!(message.contains("keeping 1 managed run going"), "{message}");
        }
        other => panic!("{other:?}"),
    }

    // A check waits for the same reason.
    match connection.call("work.verify.task", json!({})).unwrap_err() {
        HarnessError::Refused(WireError { code, .. }) => assert_eq!(code, "model_pending"),
        other => panic!("{other:?}"),
    }

    // Once the runs have ended the server must be replaced — and this "server"
    // is the test process itself, which is never signalled.
    relock(&server.shared.jobs).clear();
    let error = connection
        .call("work.enhancements.generate", json!({}))
        .unwrap_err();
    assert!(
        error.message().contains("could not be replaced"),
        "{}",
        error.message()
    );
}

#[test]
fn a_server_cannot_be_ended_when_it_holds_runs_or_is_not_the_recorded_process() {
    let dir = short_dir();
    let paths = hosted::HostPaths::under(&dir.path().join("h"));
    let status = |pid: u32, jobs: &[&str]| hosted::ServeStatus {
        protocol: 1,
        owner_id: format!("manvi-{pid}-1-ab"),
        process_id: pid,
        controller: true,
        jobs: jobs
            .iter()
            .map(|id| hosted::ServeJob {
                id: id.to_string(),
                phase: "running".into(),
            })
            .collect(),
    };
    let recorded = |pid: u32| hosted::Record {
        version: 1,
        socket: paths.socket.display().to_string(),
        owner_id: format!("manvi-{pid}-1-ab"),
        process_id: pid,
        protocol: 1,
        selection: "default".into(),
        profile: "/p".into(),
        restart: false,
        key_changed: false,
        start_us: 1,
        origin: None,
    };
    assert!(
        hosted::end_idle_server(&paths, &recorded(4242), &status(4242, &["a"]))
            .unwrap_err()
            .contains("holds runs")
    );
    // Reported pid differs from the recorded one.
    assert!(
        hosted::end_idle_server(&paths, &recorded(4242), &status(4243, &[]))
            .unwrap_err()
            .contains("not the one recorded")
    );
    // Never this process, and never init.
    let me = std::process::id();
    assert!(hosted::end_idle_server(&paths, &recorded(me), &status(me, &[])).is_err());
    assert!(hosted::end_idle_server(&paths, &recorded(1), &status(1, &[])).is_err());
}

/// The guarded primitive is what signals, so a recycled pid is never reached:
/// a live process whose start time is not the recorded one is refused, and is
/// not signalled.
#[test]
fn a_live_process_that_is_not_the_one_recorded_is_not_signalled() {
    use crate::procguard::LockedSpawn;
    use std::os::unix::process::CommandExt;
    let dir = short_dir();
    let paths = hosted::HostPaths::under(&dir.path().join("h"));
    let mut child = std::process::Command::new("/bin/sleep")
        .arg("30")
        .process_group(0)
        .spawn_locked()
        .expect("spawn a stand-in");
    let pid = child.id();
    let record = hosted::Record {
        version: 1,
        socket: paths.socket.display().to_string(),
        owner_id: format!("manvi-{pid}-1-ab"),
        process_id: pid,
        protocol: 1,
        selection: "default".into(),
        profile: "/p".into(),
        restart: false,
        key_changed: false,
        // Not this process's start time.
        start_us: 1,
        origin: None,
    };
    let status = hosted::ServeStatus {
        protocol: 1,
        owner_id: record.owner_id.clone(),
        process_id: pid,
        controller: true,
        jobs: Vec::new(),
    };
    let error = hosted::end_idle_server(&paths, &record, &status).unwrap_err();
    assert!(error.contains("different process"), "{error}");
    assert!(
        child.try_wait().unwrap().is_none(),
        "the stand-in must still be running"
    );
    let _ = child.kill();
    let _ = child.wait();
}

/// The first test's stand-in `manvi` binary: only has to exist for the
/// capability probe, whose usage line says it can serve on a socket.
fn listening_binary(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let binary = dir.join("manvi");
    std::fs::write(
        &binary,
        "#!/bin/sh\necho 'manvi serve --listen /abs/serve.sock'\n",
    )
    .unwrap();
    std::fs::set_permissions(&binary, std::fs::Permissions::from_mode(0o700)).unwrap();
    binary
}

/// Adopting is not a way round the model: a relaunch that finds a server
/// holding runs, started with another model than the one now selected, serves
/// what does not depend on the model and makes the rest wait for the runs --
/// exactly as a connection that started it would.
#[test]
fn an_adopted_server_that_holds_runs_keeps_its_model_until_they_end() {
    let _serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    plan.paths.prepare().unwrap();
    let server = FakeServer::start(&plan.paths.socket, &[("a", "running")], true);
    let selection = ModelSelection::Local {
        base_url: "http://127.0.0.1:1".into(),
        model: "other".into(),
    };
    let (connection, profile) = connection(dir.path(), plan.clone(), Some(selection));
    record_for(&plan, &server.shared, &profile, "default");

    // Reconciliation's way in: adopt, never start.
    match connection.hosted_view() {
        hosted::View::Live { jobs, .. } => assert_eq!(jobs.len(), 1),
        other => panic!("expected the server to be adopted, got {other:?}"),
    }
    assert_eq!(hosted::observed(), hosted::Observed::Hosted);

    connection
        .call("work.runs.managed.stop", json!({"id": "a"}))
        .unwrap();
    let error = connection
        .call("work.enhancements.generate", json!({}))
        .unwrap_err();
    match error {
        HarnessError::Refused(WireError { code, message, .. }) => {
            assert_eq!(code, "model_pending");
            assert!(message.contains("keeping 1 managed run going"), "{message}");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(server.shared.saw("work.enhancements.generate"), 0);

    // The runs ended: the next call goes to replace the server (which is this
    // very process here, so it is refused rather than signalled).
    relock(&server.shared.jobs).clear();
    let error = connection
        .call("work.enhancements.generate", json!({}))
        .unwrap_err();
    assert!(
        error.message().contains("could not be replaced"),
        "{}",
        error.message()
    );
}

/// A connection that was replaced and ends again later (a `Drop` after
/// `drop_sidecar`, a failed attach) is not the live one: it must not turn the
/// live connection's `Hosted` into `Detached`, which makes the quit ask as if
/// nothing held the runs.
#[test]
fn an_older_connection_ending_late_does_not_detach_the_live_one() {
    let serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    plan.paths.prepare().unwrap();
    let server = FakeServer::start(&plan.paths.socket, &[("a", "running")], true);
    let (connection, profile) = connection(dir.path(), plan.clone(), None);
    record_for(&plan, &server.shared, &profile, "default");
    let _ = &serial;

    let old = socket_sidecar(
        hosted::connect(&plan.paths.socket).unwrap(),
        &plan.paths,
        "manvi",
    )
    .unwrap();
    connection
        .call("work.runs.managed.stop", json!({"id": "a"}))
        .unwrap();
    assert_eq!(hosted::observed(), hosted::Observed::Hosted);

    old.terminate();
    assert_eq!(
        hosted::observed(),
        hosted::Observed::Hosted,
        "a connection that was never the live one took the observation back"
    );

    // The live one ending does.
    assert!(connection.shutdown());
    assert_eq!(hosted::observed(), hosted::Observed::Detached);
}

/// "Stop and Quit" must stop a hosted server's runs even when this worker is
/// not connected to it (a relaunch that has not touched the worker yet, or a
/// connection that was dropped): the quit dials it, bounded, and stops them.
/// A quit that leaves them does not even dial.
#[test]
fn a_quit_that_stops_the_runs_reaches_a_server_this_worker_is_not_connected_to() {
    let _serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    plan.paths.prepare().unwrap();
    let server = FakeServer::start(
        &plan.paths.socket,
        &[("a", "running"), ("b", "running")],
        true,
    );
    let (connection, profile) = connection(dir.path(), plan.clone(), None);
    record_for(&plan, &server.shared, &profile, "default");

    hosted::set_exit_choice(hosted::ExitChoice::Leave);
    let (left, _) = self::connection(dir.path(), plan.clone(), None);
    assert!(left.shutdown());
    assert_eq!(
        server.shared.saw("serve.status"),
        0,
        "leaving must not dial"
    );
    assert_eq!(server.shared.saw("serve.stop_all"), 0);
    assert_eq!(relock(&server.shared.jobs).len(), 2);

    // No call was ever made on this connection: nothing is connected.
    assert!(relock(&connection.slot).sidecar.is_none());
    hosted::set_exit_choice(hosted::ExitChoice::Stop);
    assert!(connection.shutdown());
    assert_eq!(server.shared.saw("serve.stop_all"), 1);
    assert!(relock(&server.shared.jobs).is_empty());

    // Closed twice (a refused call and then the quit): the second has nothing
    // left to settle and does not dial again.
    let dialled = server.shared.saw("serve.status");
    assert!(connection.shutdown());
    assert_eq!(server.shared.saw("serve.status"), dialled);
}

/// A server this app started and then cannot use is ended, so the stdio child
/// that replaces it does not run beside a detached `manvi serve`.
#[test]
fn a_fresh_server_that_cannot_be_used_is_ended_before_the_fallback() {
    use crate::procguard::LockedSpawn;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    let serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let binary = listening_binary(dir.path());
    let _binary = bind_test_binary(&serial, binary.to_str().unwrap());

    let started: Arc<Mutex<Option<FakeServer>>> = Arc::new(Mutex::new(None));
    let stand_in: Arc<Mutex<Option<std::process::Child>>> = Arc::new(Mutex::new(None));
    let paths = hosted::HostPaths::under(&dir.path().join("h"));
    let (server_slot, child_slot) = (started.clone(), stand_in.clone());
    let launch: hosted::Launcher = Arc::new(move |_command, paths: &hosted::HostPaths| {
        // The started "server" process: a real one, so there is something to end.
        let child = std::process::Command::new("/bin/sleep")
            .arg("30")
            .process_group(0)
            .spawn_locked()
            .map_err(|e| e.to_string())?;
        let pid = child.id();
        // The server answering at the socket is that process.
        let server = FakeServer::start_as(&paths.socket, &[], true, pid);
        // A server that does not serve what this build needs.
        *relock(&server.shared.unadvertised) = Some("serve.stop_all");
        *relock(&server_slot) = Some(server);
        let start_us = crate::sysload::procscan::probe_one(pid as i32)
            .map(|facts| facts.start_us)
            .unwrap_or(0);
        *relock(&child_slot) = Some(child);
        Ok(hosted::Launched {
            exited: Arc::new(AtomicBool::new(false)),
            pid,
            start_us,
        })
    });
    let plan = hosted::HostPlan {
        paths,
        launch,
        default_use: None,
    };
    let (connection, _) = connection(dir.path(), plan.clone(), None);

    // The fallback is the stdio child, which this binary is not; what matters is
    // that the hosted attempt was given up.
    let _ = connection.call("work.enhancements.configuration", json!({}));
    let observed = hosted::observed();
    assert!(
        matches!(&observed, hosted::Observed::FellBack(why) if why.contains("does not serve")),
        "{observed:?}"
    );

    let mut child = relock(&stand_in).take().expect("the launcher ran");
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("the unusable server was left running beside the fallback");
        }
        thread::sleep(Duration::from_millis(20));
    };
    assert_eq!(status.signal(), Some(libc::SIGTERM));
    assert!(connection.shutdown());
}

/// Another same-user server answering at the socket is not the one this call
/// started: its identity must not be written into `host.json`, where a later
/// launch would adopt it as GitPulse's own and stop its runs.
#[test]
fn a_fresh_server_that_is_not_the_process_just_started_is_not_recorded() {
    let serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let binary = listening_binary(dir.path());
    let _binary = bind_test_binary(&serial, binary.to_str().unwrap());

    let started: Arc<Mutex<Option<FakeServer>>> = Arc::new(Mutex::new(None));
    let slot = started.clone();
    let paths = hosted::HostPaths::under(&dir.path().join("h"));
    let launch: hosted::Launcher = Arc::new(move |_command, paths: &hosted::HostPaths| {
        // Whoever is listening answers as this process ...
        *relock(&slot) = Some(FakeServer::start(&paths.socket, &[], true));
        // ... and the launcher says it started some other one. Pid 0 is never
        // signalled (`end_unusable` refuses it), so nothing real is touched.
        Ok(hosted::Launched {
            exited: Arc::new(AtomicBool::new(false)),
            pid: 0,
            start_us: 0,
        })
    });
    let plan = hosted::HostPlan {
        paths,
        launch,
        default_use: None,
    };
    let (connection, _) = connection(dir.path(), plan.clone(), None);

    // The fallback is the stdio child, which this binary is not; what matters
    // is that the hosted attempt was given up and nothing was recorded.
    let _ = connection.call("work.enhancements.configuration", json!({}));
    let observed = hosted::observed();
    assert!(
        matches!(&observed, hosted::Observed::FellBack(why) if why.contains("not the process") && why.contains("not recorded")),
        "{observed:?}"
    );
    assert_eq!(
        hosted::read_record(&plan.paths),
        Ok(None),
        "a server that was not the started one must not become GitPulse's on disk"
    );
    assert!(connection.shutdown());
}

/// A record for a server on another socket describes another server, whatever
/// owner and pid it names.
#[test]
fn a_record_for_another_socket_is_not_adopted() {
    let _serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    plan.paths.prepare().unwrap();
    let server = FakeServer::start(&plan.paths.socket, &[("a", "running")], true);
    let (connection, profile) = connection(dir.path(), plan.clone(), None);
    record_for(&plan, &server.shared, &profile, "default");
    let mut record = hosted::read_record(&plan.paths).unwrap().unwrap();
    record.socket = "/elsewhere/serve.sock".into();
    hosted::write_record(&plan.paths, &record).unwrap();

    match connection.hosted_view() {
        hosted::View::Unknown(why) => {
            assert!(why.contains("/elsewhere/serve.sock"), "{why}");
            assert!(why.contains("was not adopted"), "{why}");
        }
        other => panic!("a record for another socket was adopted: {other:?}"),
    }
    assert_eq!(server.shared.saw("work.runs.managed.stop"), 0);
}

/// A `host.json` written before the socket was kept cannot be checked against
/// the dialled path; owner, process and profile still identify the server, so
/// it is adopted, and the unchecked path is logged rather than reported as
/// verified.
#[test]
fn a_record_without_a_socket_is_adopted_on_the_checks_that_remain() {
    let _serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    plan.paths.prepare().unwrap();
    let server = FakeServer::start(&plan.paths.socket, &[("a", "running")], true);
    let (connection, profile) = connection(dir.path(), plan.clone(), None);
    record_for(&plan, &server.shared, &profile, "default");
    let mut raw: Value =
        serde_json::from_slice(&std::fs::read(&plan.paths.record).unwrap()).unwrap();
    raw.as_object_mut().unwrap().remove("socket");
    std::fs::write(&plan.paths.record, serde_json::to_vec(&raw).unwrap()).unwrap();
    assert_eq!(
        hosted::read_record(&plan.paths).unwrap().unwrap().socket,
        "",
        "an absent path reads as unrecorded, not as some path"
    );

    match connection.hosted_view() {
        hosted::View::Live { jobs, .. } => assert_eq!(jobs.len(), 1),
        other => panic!("an older record was refused: {other:?}"),
    }
}

/// A server that is a process of its own, so it can be ended: a fake that answers as a
/// `sleep`, and is gone when that is.
struct StandIn {
    shared: Arc<Shared>,
    pid: u32,
    start_us: u64,
    ended: std::sync::mpsc::Receiver<std::process::ExitStatus>,
}

impl StandIn {
    fn start(paths: &hosted::HostPaths, jobs: &[(&str, &str)]) -> Self {
        Self::start_script(paths, jobs, "exec /bin/sleep 60")
    }

    fn start_script(paths: &hosted::HostPaths, jobs: &[(&str, &str)], script: &str) -> Self {
        use crate::procguard::LockedSpawn;
        use std::os::unix::process::CommandExt;
        paths.prepare().unwrap();
        let mut child = std::process::Command::new("/bin/sh")
            .args(["-c", script])
            .process_group(0)
            .spawn_locked()
            .expect("spawn a stand-in");
        let pid = child.id();
        let start_us = crate::sysload::procscan::probe_one(pid as i32)
            .expect("the stand-in's start time")
            .start_us;
        let server = FakeServer::start_as(&paths.socket, jobs, true, pid);
        let shared = server.shared.clone();
        let (tell, ended) = std::sync::mpsc::channel();
        thread::spawn(move || {
            let status = child.wait();
            drop(server);
            let _ = tell.send(status.expect("wait for the stand-in"));
        });
        Self {
            shared,
            pid,
            start_us,
            ended,
        }
    }

    fn record(&self, paths: &hosted::HostPaths, profile: &Path, origin: Option<hosted::Origin>) {
        let status = hosted::ServeStatus {
            protocol: 1,
            owner_id: self.shared.owner.clone(),
            process_id: self.pid,
            controller: true,
            jobs: Vec::new(),
        };
        let mut record = hosted::Record::new(paths, &status, "default", profile);
        assert_eq!(record.start_us, self.start_us);
        record.origin = origin;
        hosted::write_record(paths, &record).unwrap();
    }

    fn signal(&self) -> Option<i32> {
        use std::os::unix::process::ExitStatusExt;
        self.ended
            .recv_timeout(Duration::from_secs(10))
            .expect("the server was left running")
            .signal()
    }

    fn is_running(&self) -> bool {
        self.ended.try_recv().is_err()
    }
}

impl Drop for StandIn {
    fn drop(&mut self) {
        let _ = crate::procguard::signal::signal_process(
            self.pid as i32,
            self.start_us,
            &|pid| crate::sysload::procscan::probe_one(pid).map(|facts| facts.start_us),
            libc::SIGKILL,
            "the end of a test",
        );
    }
}

fn a_repository(top: &Path) -> PathBuf {
    std::fs::create_dir_all(top.join(".git/objects")).unwrap();
    std::fs::create_dir_all(top.join(".git/refs")).unwrap();
    std::fs::write(top.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    std::fs::create_dir_all(top.join("tools")).unwrap();
    std::fs::write(top.join("tools/manvi"), "#!/bin/sh\n").unwrap();
    top.to_path_buf()
}

/// The program and the folders of its `PATH`: either one in a repository that is opened
/// while the server runs ends it. It is told to stop its runs first, nothing else reaches
/// it, and the person is told that they ended.
#[test]
fn a_hosted_server_is_ended_when_the_repository_it_came_from_is_opened() {
    crate::engine::process::forget_damaged_repositories();
    let serial = test_serial();
    let _reset = Reset;
    let _none = bind_no_binary(&serial);
    for folder_only in [false, true] {
        hosted::forget_interrupted();
        let dir = short_dir();
        let repo = a_repository(&dir.path().join("repo"));
        let plan = plan_in(dir.path(), None);
        let server = StandIn::start(&plan.paths, &[("a", "running"), ("b", "running")]);
        let (connection, profile) = connection(dir.path(), plan.clone(), None);
        let mut origin = from_outside();
        if folder_only {
            origin.handed.insert(0, repo.join("tools"));
        } else {
            origin.program = repo.join("tools/manvi").display().to_string();
        }
        server.record(&plan.paths, &profile, Some(origin));
        let told: Arc<Mutex<Vec<String>>> = Arc::default();
        let heard = told.clone();
        connection.on_runs_lost(Arc::new(move |runs| relock(&heard).extend(runs)));

        let ask = || connection.call("work.runs.managed.stop", json!({"id": "x"}));
        ask().expect("nothing speaks against it yet");
        assert_eq!(server.shared.saw("work.runs.managed.stop"), 1);
        assert_eq!(hosted::interrupted_sentence(), None);

        crate::engine::process::note_repository(&repo);
        ask().expect_err("there is no other Manvi");
        assert_eq!(server.signal(), Some(libc::SIGTERM));
        assert_eq!(server.shared.saw("work.runs.managed.stop"), 1);
        assert_eq!(server.shared.saw("serve.stop_all"), 1);
        assert_eq!(*relock(&told), ["a", "b"]);
        assert_eq!(
            hosted::interrupted_sentence().as_deref(),
            Some("Waylode ended 2 agent runs, because their agent runtime was not known to come from outside your projects.")
        );
        assert!(managed_hosting()
            .detail
            .starts_with("Waylode ended 2 agent runs"));
    }
}

/// A server an earlier build recorded: nobody knows where it came from. It is ended and one
/// that is known takes its place, whose origin is written down.
#[test]
fn a_server_of_unknown_origin_is_replaced() {
    let serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let binary = listening_binary(dir.path());
    let _binary = bind_test_binary(&serial, binary.to_str().unwrap());
    let started = Arc::new(Mutex::new(None));
    let plan = plan_in(dir.path(), Some(started.clone()));
    let server = StandIn::start(&plan.paths, &[]);
    let (connection, profile) = connection(dir.path(), plan.clone(), None);
    server.record(&plan.paths, &profile, None);

    connection
        .call("work.runs.managed.stop", json!({"id": "a"}))
        .expect("answered by the new one");
    assert_eq!(server.signal(), Some(libc::SIGTERM));
    assert_eq!(server.shared.saw("work.runs.managed.stop"), 0);
    assert_eq!(server.shared.saw("serve.stop_all"), 0, "it held no run");
    assert_eq!(hosted::interrupted_sentence(), None);
    let new = relock(&started).take().expect("a new one was started");
    assert_eq!(new.shared.saw("work.runs.managed.stop"), 1);
    let origin = hosted::read_record(&plan.paths)
        .unwrap()
        .unwrap()
        .origin
        .expect("written down");
    assert_eq!(origin.program, binary.display().to_string());
    assert!(!origin.handed.is_empty());
    assert!(connection.shutdown());
}

/// With a start time that is not the recorded one, the process is somebody else's: it and
/// its runs are left alone, and it is not used.
#[test]
fn a_server_of_unknown_origin_that_is_not_the_recorded_process_is_left_alone() {
    let _serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    let server = StandIn::start(&plan.paths, &[("a", "running")]);
    let (connection, profile) = connection(dir.path(), plan.clone(), None);
    server.record(&plan.paths, &profile, None);
    let mut record = hosted::read_record(&plan.paths).unwrap().unwrap();
    record.start_us -= 1;
    hosted::write_record(&plan.paths, &record).unwrap();

    let error = connection
        .call("work.runs.managed.stop", json!({"id": "a"}))
        .expect_err("not used");
    let shown = crate::engine::process::for_a_person(error.message());
    assert!(shown.contains("could not end it"), "{shown}");
    assert!(shown.contains(&server.pid.to_string()), "{shown}");
    assert!(!shown.contains("os error"), "{shown}");
    assert_eq!(server.shared.saw("work.runs.managed.stop"), 0);
    assert_eq!(server.shared.saw("serve.stop_all"), 0);
    assert!(server.is_running());
    assert_eq!(hosted::interrupted_sentence(), None);
}

/// Reading what a server holds uses it as well.
#[test]
fn a_server_of_unknown_origin_is_not_adopted_for_its_runs() {
    let _serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    let server = StandIn::start(&plan.paths, &[("a", "running")]);
    let (connection, profile) = connection(dir.path(), plan.clone(), None);
    server.record(&plan.paths, &profile, None);
    assert_eq!(connection.hosted_view(), hosted::View::Gone);
    assert_eq!(server.signal(), Some(libc::SIGTERM));
    assert_eq!(server.shared.saw("serve.stop_all"), 1);
}

/// Most machines lack some of the folders Waylode adds to a `PATH`. The same server answers
/// every question, and keeps its runs.
#[test]
fn a_hosted_server_with_a_folder_that_is_not_there_goes_on_answering() {
    let _serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    let server = StandIn::start(&plan.paths, &[("a", "running")]);
    let (connection, profile) = connection(dir.path(), plan.clone(), None);
    let mut origin = from_outside();
    origin.handed.push(dir.path().join("go/bin"));
    server.record(&plan.paths, &profile, Some(origin));
    for asked in 1..=2 {
        connection
            .call("work.runs.managed.stop", json!({"id": "x"}))
            .expect("answered");
        assert_eq!(server.shared.saw("work.runs.managed.stop"), asked);
    }
    assert_eq!(server.shared.saw("serve.status"), 1, "one connection");
    assert_eq!(server.shared.saw("serve.stop_all"), 0);
    assert!(server.is_running());
    assert_eq!(hosted::interrupted_sentence(), None);
}

/// The person is told about the runs that ended, not about the ones that were asked to.
#[test]
fn only_runs_that_ended_are_said_to_have_ended() {
    let _serial = test_serial();
    let _reset = Reset;
    let dir = short_dir();
    let plan = plan_in(dir.path(), None);
    let stays = "trap '' TERM; while :; do /bin/sleep 1; done";
    let server = StandIn::start_script(&plan.paths, &[("a", "running"), ("b", "running")], stays);
    // Until the shell has set its trap the signal would end it.
    thread::sleep(Duration::from_millis(500));
    *relock(&server.shared.stubborn) = vec!["b".into()];
    let (connection, profile) = connection(dir.path(), plan.clone(), None);
    server.record(&plan.paths, &profile, None);
    connection
        .call("work.runs.managed.stop", json!({"id": "x"}))
        .expect_err("not used");
    assert!(server.is_running());
    assert_eq!(
        hosted::interrupted_sentence().as_deref(),
        Some("Waylode ended 1 agent run, because its agent runtime was not known to come from outside your projects.")
    );
}

/// What a server that names no model and holds a run does with a check.
fn check_against(recorded: &str, now: &str, key_changed: bool) -> (Result<(), String>, usize) {
    let dir = short_dir();
    let mut plan = plan_in(dir.path(), None);
    plan.default_use = Some(now.into());
    plan.paths.prepare().unwrap();
    let server = FakeServer::start(&plan.paths.socket, &[("a", "running")], true);
    let (connection, profile) = connection(dir.path(), plan.clone(), None);
    record_for(&plan, &server.shared, &profile, recorded);
    if key_changed {
        hosted::mark_key_changed(&plan.paths).unwrap();
    }
    let sent = match connection.call("work.verify.task", json!({})) {
        Ok(_) => Ok(()),
        Err(HarnessError::Refused(WireError { code, .. })) => Err(code),
        Err(other) => panic!("{other:?}"),
    };
    (sent, server.shared.saw("work.verify.task"))
}

#[test]
fn a_check_waits_for_a_server_that_may_send_elsewhere_and_not_between_two_claude_ones() {
    let _serial = test_serial();
    let _reset = Reset;
    let cloud = "cloud|anthropic||m";
    assert_eq!(
        check_against(&format!("default|use={cloud}"), "bedrock|bedrock||m", false),
        (Err("model_pending".to_string()), 0)
    );
    assert_eq!(check_against("claude|m|key", cloud, false), (Ok(()), 1));
    // The server still holds the key that was replaced or removed.
    assert_eq!(
        check_against("claude|m|key", cloud, true),
        (Err("model_pending".to_string()), 0)
    );
}
