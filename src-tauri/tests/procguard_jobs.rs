//! Windows: a child this process owns must not be running after this process
//! is not, and a program a person opened must be.
//!
//! `procguard::spawn` gives each owned child a kill-on-close Job Object of its
//! own, and puts no Waylode process in one. Every claim that rests on is a
//! claim about what Windows does when a handle closes, which no macOS run and
//! no cross-compile can show, so each is asserted here against real processes:
//! an "owner" (this test binary, re-executed) spawns through the seam, and the
//! test then ends the owner the way a crash would and looks at what is left.
//!
//! What is left is read through process handles opened while every process was
//! alive, never by pid afterwards: a pid can be handed to an unrelated process
//! the moment its owner exits.
//!
//! Each helper is one of the `role_*` tests below. Run without the fixture
//! directory in the environment (the normal run) a role does nothing.
#![cfg(windows)]

// The hermetic test environment: a per-process home, git config and trust
// store, rewritten before `main`. See `src/test_support/env.rs`.
#[path = "../src/test_support/env.rs"]
mod hermetic_env;

use std::ffi::OsString;
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::Duration;
use waylode_lib::procguard::{self, LockedSpawn, Ownership};
use windows_sys::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0, WAIT_TIMEOUT};
use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
    SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION, JOB_OBJECT_LIMIT_BREAKAWAY_OK,
    JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, QueryFullProcessImageNameW, TerminateProcess,
    WaitForSingleObject, CREATE_BREAKAWAY_FROM_JOB, DETACHED_PROCESS, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
};

/// The fixture directory. Its presence is what makes a `role_*` test act. The
/// `WAYLODE_TEST_` prefix is one the hermetic constructor leaves in place.
const DIR_ENV: &str = "WAYLODE_TEST_JOBS_DIR";
/// What the owner does with its child: see `role_owner`.
const MODE_ENV: &str = "WAYLODE_TEST_JOBS_MODE";
/// What the owner's child does: `hold`, `exit` or `breakaway`.
const CHILD_ENV: &str = "WAYLODE_TEST_JOBS_CHILD";

/// How long a helper stays alive when nothing ends it. Long enough for any
/// assertion here, short enough that a leaked helper is gone soon after.
const HOLD: Duration = Duration::from_secs(120);

/// How long a fixture gets to reach a state it reports in a file.
const READY_WAIT: Duration = Duration::from_secs(60);

/// How long a process may take to die once what held it is gone. Generous: a
/// console client gets five seconds from Windows to answer CTRL_CLOSE.
const DEATH_WAIT: Duration = Duration::from_secs(30);

/// How long a process that must survive is watched before it is believed.
const SURVIVAL_WATCH: Duration = Duration::from_secs(4);

/// The fixture directory, in a helper; `None` in the normal run.
fn fixture_dir() -> Option<PathBuf> {
    std::env::var_os(DIR_ENV).map(PathBuf::from)
}

/// Writes a file the other side waits for, whole or not at all.
fn publish(dir: &Path, name: &str, body: &str) {
    let staged = dir.join(format!("{name}.tmp"));
    std::fs::write(&staged, body).expect("write a fixture file");
    std::fs::rename(&staged, dir.join(name)).expect("publish a fixture file");
}

/// This test binary, run as one role.
fn role(name: &str) -> Command {
    let mut command = Command::new(std::env::current_exe().expect("current exe"));
    command.args(["--exact", name, "--nocapture"]);
    command
}

/// A process this suite started, held by handle. Dropping it ends the process:
/// no helper outlives the test that made it.
struct Held {
    handle: HANDLE,
    what: &'static str,
    pid: u32,
    /// The `Child` this handle belongs to, when the test started it itself:
    /// reaped once the process has been ended.
    started: Option<Child>,
}

impl Held {
    /// Opens `pid`, and refuses anything that is not this test binary: a
    /// pid read from a file could have been recycled, and this handle is one
    /// that terminates.
    fn open(pid: u32, what: &'static str) -> Held {
        // SAFETY: plain call; the handle is closed by `Drop`.
        let handle = unsafe {
            OpenProcess(
                PROCESS_SYNCHRONIZE | PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                0,
                pid,
            )
        };
        assert!(
            !handle.is_null(),
            "{what} (pid {pid}) could not be opened: {}",
            std::io::Error::last_os_error()
        );
        let mut name = [0u16; 1024];
        let mut len = name.len() as u32;
        // SAFETY: the handle is live; the buffer and its length are passed together.
        let named = unsafe {
            QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, name.as_mut_ptr(), &mut len)
        };
        let image = PathBuf::from(String::from_utf16_lossy(&name[..len as usize]));
        let ours = std::env::current_exe().expect("current exe");
        let same = named != 0
            && image
                .file_name()
                .zip(ours.file_name())
                .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b));
        if !same {
            // Not ours: close without terminating, then fail.
            // SAFETY: the handle was opened above and is closed once.
            unsafe { CloseHandle(handle) };
            panic!(
                "{what} (pid {pid}) is {}, not this test binary: the pid was recycled",
                image.display()
            );
        }
        Held {
            handle,
            what,
            pid,
            started: None,
        }
    }

    /// Holds a helper the test started, and reaps it when it is ended.
    fn owning(child: Child, what: &'static str) -> Held {
        let mut held = Held::open(child.id(), what);
        held.started = Some(child);
        held
    }

    /// Whether the process ended within `limit` (scaled for a loaded host).
    fn dies_within(&self, limit: Duration) -> bool {
        let millis = hermetic_env::coverage_relaxed(limit).as_millis() as u32;
        // SAFETY: the handle is live for as long as `self` is.
        unsafe { WaitForSingleObject(self.handle, millis) == WAIT_OBJECT_0 }
    }

    /// Whether the process was still running after all of `span`.
    fn outlives(&self, span: Duration) -> bool {
        // SAFETY: as above.
        unsafe { WaitForSingleObject(self.handle, span.as_millis() as u32) == WAIT_TIMEOUT }
    }

    fn must_die(&self, why: &str, fixture: &Fixture) {
        assert!(
            self.dies_within(DEATH_WAIT),
            "{} (pid {}) is still running {DEATH_WAIT:?} later: {why}\n{}",
            self.what,
            self.pid,
            fixture.logs()
        );
    }

    fn must_survive(&self, why: &str, fixture: &Fixture) {
        assert!(
            self.outlives(SURVIVAL_WATCH),
            "{} (pid {}) ended: {why}\n{}",
            self.what,
            self.pid,
            fixture.logs()
        );
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        // SAFETY: the handle is live; ending a process that already ended fails
        // harmlessly, and the handle is closed exactly once.
        unsafe {
            TerminateProcess(self.handle, 1);
            CloseHandle(self.handle);
        }
        if let Some(mut child) = self.started.take() {
            let _ = child.wait();
        }
    }
}

/// A fixture directory and the helpers started in it.
struct Fixture {
    dir: tempfile::TempDir,
}

impl Fixture {
    fn new() -> Fixture {
        Fixture {
            dir: tempfile::tempdir().expect("fixture dir"),
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// A helper command for this fixture, its output kept for failure messages.
    fn helper(&self, name: &str, mode: &str, child: &str) -> Command {
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.path().join("helpers.log"))
            .expect("helper log");
        let mut command = role(name);
        command
            .env(DIR_ENV, self.path())
            .env(MODE_ENV, mode)
            .env(CHILD_ENV, child)
            .stdin(Stdio::null())
            .stdout(log.try_clone().expect("clone helper log"))
            .stderr(log);
        command
    }

    fn start(&self, name: &str, mode: &str, child: &str) -> Child {
        self.helper(name, mode, child)
            .spawn_locked()
            .unwrap_or_else(|error| panic!("could not start {name}: {error}"))
    }

    fn logs(&self) -> String {
        let mut text = String::new();
        for name in ["helpers.log", "error"] {
            let body = std::fs::read_to_string(self.path().join(name))
                .unwrap_or_else(|error| format!("(unreadable: {error})"));
            text.push_str(&format!("--- {name} ---\n{}\n", body.trim()));
        }
        text
    }

    /// Waits for a helper to publish `name` and returns what it wrote. A
    /// helper that published `error` instead could not build what the test
    /// needs, which is a failure with its reason, never a pass.
    fn read(&self, name: &str) -> String {
        let (file, error) = (self.path().join(name), self.path().join("error"));
        let appeared = hermetic_env::wait_until(READY_WAIT, || file.exists() || error.exists());
        if error.exists() {
            panic!(
                "a helper could not build the precondition for this test: {}\n{}",
                std::fs::read_to_string(&error).unwrap_or_default(),
                self.logs()
            );
        }
        assert!(
            appeared,
            "no helper published {name} within {READY_WAIT:?}\n{}",
            self.logs()
        );
        std::fs::read_to_string(&file).expect("read a fixture file")
    }

    /// The pids a helper published in `name`, in the order it wrote them.
    fn pids(&self, name: &str) -> Vec<u32> {
        let text = self.read(name);
        let pids: Vec<u32> = text
            .split_whitespace()
            .map(|pid| pid.parse().expect("a pid"))
            .collect();
        assert!(
            pids.iter().all(|pid| *pid > 4),
            "{name} names a system pid: {text}"
        );
        pids
    }
}

/// Ends `owner` the way a crash or `taskkill /F` does: no handler runs, no
/// sweep, no destructor. Whatever happens to its children is the kernel's doing.
fn crash(owner: &mut Child) {
    owner.kill().expect("terminate the owner");
    owner.wait().expect("reap the owner");
}

// ── roles ───────────────────────────────────────────────────────────────────

/// Holds until something ends it.
#[test]
fn role_sleeper() {
    if fixture_dir().is_none() {
        return;
    }
    std::thread::sleep(HOLD);
}

/// The owner's child: starts a grandchild, publishes `pids` as "child
/// grandchild", then holds or exits as `CHILD_ENV` says.
#[test]
fn role_child() {
    let Some(dir) = fixture_dir() else { return };
    let behaviour = std::env::var(CHILD_ENV).unwrap_or_default();
    let mut grandchild = role("role_sleeper");
    grandchild
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let started = if behaviour == "breakaway" {
        // What a launcher that means to outlive its parent's job asks for.
        procguard::spawn_locked_with_flags(&mut grandchild, CREATE_BREAKAWAY_FROM_JOB)
    } else {
        grandchild.spawn_locked()
    };
    let grandchild = match started {
        Ok(grandchild) => grandchild,
        Err(error) => {
            publish(
                &dir,
                "error",
                &format!("the child could not start its grandchild: {error}"),
            );
            return;
        }
    };
    publish(
        &dir,
        "pids",
        &format!("{} {}", std::process::id(), grandchild.id()),
    );
    if behaviour != "exit" {
        std::thread::sleep(HOLD);
    }
}

/// The process under test: spawns `role_child` through the seam and then
/// does what `MODE_ENV` says with it.
#[test]
fn role_owner() {
    let Some(dir) = fixture_dir() else { return };
    let mode = std::env::var(MODE_ENV).unwrap_or_default();
    if mode == "no-room" {
        match nest_until_refused() {
            // Kept for the failure message of the test.
            Ok(refused) => println!("{refused}"),
            Err(why) => {
                publish(&dir, "error", &why);
                return;
            }
        }
    }
    let ownership = if mode == "person" {
        Ownership::PersonLaunched("procguard_jobs: a stand-in for an editor")
    } else {
        Ownership::Owned
    };
    let mut command = role(if mode == "no-room" {
        "role_brief"
    } else {
        "role_child"
    });
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let (mut child, registration) =
        match procguard::spawn(&mut command, "jobs fixture child", ownership) {
            Ok(started) => started,
            Err(error) => {
                publish(&dir, "error", &format!("procguard::spawn failed: {error}"));
                return;
            }
        };
    match mode.as_str() {
        // Held until the test ends this process from outside.
        "owned" | "person" => {}
        // The child exits by itself and is reaped the ordinary way.
        "reap" => {
            let status = registration.reap(|| child.wait());
            publish(&dir, "reaped", &format!("{status:?}"));
        }
        // Nothing reaps the child; its registration just goes away.
        "drop" => {
            // Wait for the tree to exist before taking it down.
            let pids = dir.join("pids");
            hermetic_env::wait_until(READY_WAIT, || pids.exists());
            drop(registration);
            publish(&dir, "dropped", "");
        }
        // The child has exited and left a helper; then the kill path runs.
        "stop-after-exit" => {
            let exited = hermetic_env::wait_until(READY_WAIT, || registration.exited(&mut child));
            // The test opens the helper before the job closes: a pid read from
            // `pids` could otherwise already be gone, and cannot be opened.
            let go = dir.join("go");
            hermetic_env::wait_until(READY_WAIT, || go.exists());
            let status = registration.stop_and_reap(&mut child, Duration::ZERO);
            publish(&dir, "stopped", &format!("exited={exited} {status:?}"));
        }
        // The child cannot be put in a job here: it must still run, and the
        // seam must say it is uncontained.
        "no-room" => {
            let status = registration.reap(|| child.wait());
            let seen = procguard::containment();
            publish(
                &dir,
                "report",
                &format!(
                    "ran={} contained={} uncontained={} active={} reason={}",
                    status.is_ok_and(|status| status.success()),
                    seen.contained,
                    seen.uncontained,
                    seen.is_active(),
                    seen.last_error.unwrap_or_default()
                ),
            );
        }
        other => {
            publish(&dir, "error", &format!("unknown owner mode {other:?}"));
            return;
        }
    }
    std::thread::sleep(HOLD);
}

/// A child that proves it ran and exits at once.
#[test]
fn role_brief() {
    let Some(dir) = fixture_dir() else { return };
    publish(&dir, "brief-ran", "");
}

/// How many nested jobs [`nest_until_refused`] will try before giving up.
/// Far above any depth a kernel is likely to allow, so reaching it means the
/// kernel accepts unbounded nesting and the precondition cannot be built.
const NEST_LIMIT: usize = 1000;

/// Puts this process in nested jobs, one inside the next, until the kernel
/// refuses another: from then on every child of this process inherits a job
/// chain that has no room left, so `AssignProcessToJobObject` for the fresh
/// job the seam makes for it is refused for real.
///
/// What does not do this, each measured on Windows 11 build 26300 (the CI
/// runners behave the same): an outer job with `JOB_OBJECT_UILIMIT_HANDLES`
/// (or every UI limit), a tight `ActiveProcessLimit`, a per-process time limit.
/// The documented UI-limit rule is about the job being assigned *to*
/// (`AssignProcessToJobObject`, `hJob`: "it cannot have UI limits set"), and
/// the seam's own job sets none. The kernel's depth limit on a job chain is
/// not documented, so the loop finds it instead of assuming a number.
fn nest_until_refused() -> Result<String, String> {
    for nested in 0..NEST_LIMIT {
        // SAFETY: an unnamed job with default security. The handle is leaked
        // on purpose: this process must stay in every job for the rest of its
        // life, and jobs without limits end nothing when closed.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        if job.is_null() {
            return Err(format!(
                "CreateJobObjectW after {nested} nested jobs: {}",
                std::io::Error::last_os_error()
            ));
        }
        // SAFETY: the pseudo-handle of this process needs no closing.
        if unsafe { AssignProcessToJobObject(job, GetCurrentProcess()) } == 0 {
            return Ok(format!(
                "the kernel refused job number {} with: {}",
                nested + 1,
                std::io::Error::last_os_error()
            ));
        }
    }
    Err(format!(
        "{NEST_LIMIT} nested jobs were all accepted: no refusal to build the precondition from"
    ))
}

/// Starts a detached child through `procguard::spawn_detached` once the test
/// says go (by then the test has put this process in the job under test), and
/// publishes its pid.
#[test]
fn role_detacher() {
    let Some(dir) = fixture_dir() else { return };
    let go = dir.join("go");
    if !hermetic_env::wait_until(READY_WAIT, || go.exists()) {
        publish(&dir, "error", "the detacher was never told to go");
        return;
    }
    let exe = std::env::current_exe().expect("current exe");
    let args = ["--exact", "role_sleeper", "--nocapture"].map(OsString::from);
    match procguard::spawn_detached(&exe, &args) {
        Ok(pid) => publish(&dir, "detached", &pid.to_string()),
        Err(error) => publish(&dir, "error", &format!("spawn_detached failed: {error}")),
    }
    std::thread::sleep(HOLD);
}

/// Owns a pseudoconsole with `role_pty_child` (or `role_sleeper` in `no-room`
/// mode) attached, assigns the spawned shell to a kill-on-close `PtyJob`, and
/// holds or closes it according to `MODE_ENV`.
#[test]
fn role_pty_owner() {
    let Some(dir) = fixture_dir() else { return };
    let mode = std::env::var(MODE_ENV).unwrap_or_default();
    if mode == "no-room" {
        match nest_until_refused() {
            Ok(refused) => println!("{refused}"),
            Err(why) => {
                publish(&dir, "error", &why);
                return;
            }
        }
    }
    let pair = match portable_pty::native_pty_system().openpty(portable_pty::PtySize {
        rows: 24,
        cols: 80,
        pixel_width: 0,
        pixel_height: 0,
    }) {
        Ok(pair) => pair,
        Err(error) => {
            publish(&dir, "error", &format!("openpty failed: {error}"));
            return;
        }
    };
    let mut command =
        portable_pty::CommandBuilder::new(std::env::current_exe().expect("current exe"));
    command.args([
        "--exact",
        if mode == "no-room" {
            "role_sleeper"
        } else {
            "role_pty_child"
        },
        "--nocapture",
    ]);
    let spawned = procguard::with_inheritance_lock(|| pair.slave.spawn_command(command));
    let mut child = match spawned {
        Ok(child) => child,
        Err(error) => {
            publish(&dir, "error", &format!("the PTY spawn failed: {error}"));
            return;
        }
    };
    let job = child
        .process_id()
        .and_then(|pid| procguard::PtyJob::contain_pid(pid, "procguard_jobs pty"));
    // A pseudoconsole nobody reads fills its pipe and stalls its clients, and
    // one nobody answers stalls them too: ConPTY asks the terminal where its
    // cursor is (DSR 6, `ESC [ 6 n`) once, when its console starts, and holds
    // every client until the answer comes. Windows 11 and the runners' conhost
    // do this; a terminal always answers, so this one does, with the home
    // position. Without it the shell stand-in never runs and never publishes.
    let writer = pair.master.take_writer();
    if let (Ok(mut reader), Ok(mut writer)) = (pair.master.try_clone_reader(), writer) {
        std::thread::spawn(move || {
            const REQUEST: &[u8] = b"\x1b[6n";
            let mut seen = Vec::new();
            let mut chunk = [0u8; 4096];
            while let Some(read) = reader.read(&mut chunk).ok().filter(|read| *read > 0) {
                seen.extend_from_slice(&chunk[..read]);
                let requests = seen
                    .windows(REQUEST.len())
                    .filter(|w| *w == REQUEST)
                    .count();
                // Keep a possibly split request's start for the next read.
                let keep = seen.len().saturating_sub(REQUEST.len() - 1);
                seen.drain(..keep);
                for _ in 0..requests {
                    println!("role_pty_owner: answering a cursor position request");
                    if writer
                        .write_all(b"\x1b[1;1R")
                        .and_then(|()| writer.flush())
                        .is_err()
                    {
                        return;
                    }
                }
            }
        });
    }
    match mode.as_str() {
        "" => {}
        "close" => {
            let go = dir.join("go");
            if !hermetic_env::wait_until(READY_WAIT, || go.exists()) {
                publish(&dir, "error", "the PTY owner was never told to close");
                return;
            }
            let _ = child.kill();
            drop(pair.master);
            if let Some(ref job) = job {
                if let Err(error) = job.terminate(1) {
                    publish(&dir, "error", &format!("PtyJob::terminate failed: {error}"));
                    return;
                }
            }
            publish(&dir, "closed", "");
        }
        "no-room" => {
            let alive = child.try_wait().is_ok_and(|status| status.is_none());
            let seen = procguard::containment();
            let _ = child.kill();
            let _ = child.wait();
            drop(pair.master);
            publish(
                &dir,
                "report",
                &format!(
                    "alive={alive} job_none={} contained={} uncontained={} reason={}",
                    job.is_none(),
                    seen.contained,
                    seen.uncontained,
                    seen.last_error.unwrap_or_default()
                ),
            );
            return;
        }
        other => {
            publish(&dir, "error", &format!("unknown PTY owner mode {other:?}"));
            return;
        }
    }
    std::thread::sleep(HOLD);
    drop(job);
    drop(child);
}

/// The shell stand-in: a console client of the pseudoconsole. It starts one
/// child that stays on that console and one that detaches from it, and
/// publishes `pty-pids` as "self attached detached".
#[test]
fn role_pty_child() {
    let Some(dir) = fixture_dir() else { return };
    let quiet = |command: &mut Command| {
        command
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null());
    };
    let mut attached = role("role_sleeper");
    quiet(&mut attached);
    let mut detached = role("role_sleeper");
    quiet(&mut detached);
    // No console at all: what a GUI program, or a tool that detaches, has.
    let detached = procguard::spawn_locked_with_flags(&mut detached, DETACHED_PROCESS);
    match (attached.spawn_locked(), detached) {
        (Ok(attached), Ok(detached)) => publish(
            &dir,
            "pty-pids",
            &format!("{} {} {}", std::process::id(), attached.id(), detached.id()),
        ),
        (attached, detached) => publish(
            &dir,
            "error",
            &format!(
                "the PTY child could not start its children: {:?} / {:?}",
                attached.err(),
                detached.err()
            ),
        ),
    }
    std::thread::sleep(HOLD);
}

// ── what is asserted ────────────────────────────────────────────────────────

/// Starts an owner whose child and grandchild are up, and holds all three.
fn owner_with_tree(fixture: &Fixture, mode: &str, child: &str) -> (Child, Held, Held) {
    let owner = fixture.start("role_owner", mode, child);
    let pids = fixture.pids("pids");
    assert_eq!(pids.len(), 2, "pids: {pids:?}");
    let child = Held::open(pids[0], "the owned child");
    let grandchild = Held::open(pids[1], "the grandchild");
    (owner, child, grandchild)
}

/// The guarantee #65 is about: the owner is ended with no chance to sweep, and
/// the whole tree of what it owned goes with it.
#[test]
fn an_owned_childs_grandchild_dies_when_the_owner_is_killed() {
    let fixture = Fixture::new();
    let (mut owner, child, grandchild) = owner_with_tree(&fixture, "owned", "hold");
    crash(&mut owner);
    child.must_die("its owner was killed and it was Owned", &fixture);
    grandchild.must_die(
        "its owner was killed; a job that held only the direct child would leave it",
        &fixture,
    );
}

/// The other half, and the review finding that sent the first attempt back:
/// what a person opened stays open when Waylode goes.
#[test]
fn a_person_launched_childs_grandchild_survives_the_owner() {
    let fixture = Fixture::new();
    let (mut owner, child, grandchild) = owner_with_tree(&fixture, "person", "hold");
    crash(&mut owner);
    child.must_survive("it was PersonLaunched, so no job should hold it", &fixture);
    grandchild.must_survive("it descends from a PersonLaunched child", &fixture);
}

/// A child that exits by itself and is reaped has kill-on-close cleared before
/// its job is closed, so what it left running (a git fsmonitor daemon, a
/// credential helper's browser) is not ended at the reap, nor when the owner
/// later goes. If this fails, "clear, then close" does not do what the seam
/// relies on.
#[test]
fn a_normally_reaped_child_leaves_its_descendants_running() {
    let fixture = Fixture::new();
    let mut owner = fixture.start("role_owner", "reap", "exit");
    let pids = fixture.pids("pids");
    let grandchild = Held::open(pids[1], "the grandchild of a child that exited");
    let reaped = fixture.read("reaped");
    grandchild.must_survive(
        &format!("its parent was reaped normally ({reaped})"),
        &fixture,
    );
    crash(&mut owner);
    grandchild.must_survive("the owner went after releasing its job", &fixture);
}

/// A registration dropped with its child unreaped takes the tree, as it kills
/// the process group on Unix.
#[test]
fn a_dropped_registration_takes_the_tree() {
    let fixture = Fixture::new();
    let (owner, child, grandchild) = owner_with_tree(&fixture, "drop", "hold");
    let _owner = Held::owning(owner, "the owner");
    fixture.read("dropped");
    child.must_die("its registration was dropped unreaped", &fixture);
    grandchild.must_die("its parent's registration was dropped unreaped", &fixture);
}

/// The helper an exited child left behind: the tree walk cannot find it (its
/// parent is gone), so only the job closing takes it. The Unix twin is
/// `stop_and_reap_sweeps_a_helper_an_exited_child_left_behind`.
#[test]
fn stop_and_reap_takes_a_helper_an_exited_child_left_behind() {
    let fixture = Fixture::new();
    let _owner = Held::owning(
        fixture.start("role_owner", "stop-after-exit", "exit"),
        "the owner",
    );
    let pids = fixture.pids("pids");
    let grandchild = Held::open(pids[1], "the helper an exited child left");
    // Only now may the owner end the job: until the helper is held by handle it
    // could die first and its pid would no longer open (os error 87).
    publish(fixture.path(), "go", "");
    let stopped = fixture.read("stopped");
    grandchild.must_die(
        &format!("stop_and_reap ran after its parent exited ({stopped})"),
        &fixture,
    );
}

/// The job allows breakaway and never silent breakaway: a descendant that asks
/// to leave does, and nothing else does. This is the analogue of `setsid`.
#[test]
fn a_descendant_that_asks_to_break_away_survives() {
    let fixture = Fixture::new();
    let (mut owner, child, grandchild) = owner_with_tree(&fixture, "owned", "breakaway");
    crash(&mut owner);
    child.must_die("it did not ask to break away", &fixture);
    grandchild.must_survive("it was started with CREATE_BREAKAWAY_FROM_JOB", &fixture);
}

/// Where a child cannot be put in a job, it still runs, and the seam reports
/// it as uncontained instead of counting it as contained.
///
/// The refusal is a real one. The owner nests itself in jobs until the kernel
/// accepts no more ([`nest_until_refused`]), so the fresh job the seam makes
/// for its child has nowhere left to go in the chain the child inherits. (An
/// outer job with UI limits, which this test used to rely on, does not stop
/// nesting on current Windows.) Where the kernel never refuses, the helper
/// publishes why and this test fails with that reason: it never passes
/// without having run.
#[test]
fn a_child_that_cannot_join_a_job_still_runs_and_is_reported_uncontained() {
    let fixture = Fixture::new();
    let owner = fixture.start("role_owner", "no-room", "hold");
    let _owner = Held::owning(owner, "the owner");
    let report = fixture.read("report");
    assert!(
        fixture.path().join("brief-ran").exists(),
        "the child that could not be contained did not run: {report}\n{}",
        fixture.logs()
    );
    assert!(
        report.starts_with(
            "ran=true contained=0 uncontained=1 active=false reason=jobs fixture child: "
        ),
        "an uncontained child was not reported as one: {report}"
    );
    assert!(
        report.contains("AssignProcessToJobObject"),
        "the reason names no job call: {report}"
    );
}

/// An owned child starts suspended and must always be resumed: one that was
/// not would hang until its caller's timeout. `ping -n 2` exits by itself
/// in about a second if, and only if, it was allowed to run. The same
/// `Command`, spawned again without the seam, must not start suspended
/// either: the seam takes the flag back off.
#[test]
fn a_spawned_child_is_never_left_suspended() {
    let mut command = Command::new("ping");
    command
        .args(["-n", "2", "127.0.0.1"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let (mut child, registration) =
        procguard::spawn(&mut command, "ping", Ownership::Owned).expect("spawn ping");
    let finished = hermetic_env::wait_until(DEATH_WAIT, || {
        matches!(registration.poll(|| child.try_wait()), Ok(Some(_)))
    });
    if !finished {
        registration.kill_tree(&mut child);
        let _ = registration.reap(|| child.wait());
        panic!("an owned child was still running {DEATH_WAIT:?} later: it was never resumed");
    }

    let mut again = command
        .spawn_locked()
        .expect("spawn the same command again");
    let finished = hermetic_env::wait_until(DEATH_WAIT, || matches!(again.try_wait(), Ok(Some(_))));
    if !finished {
        let _ = again.kill();
        let _ = again.wait();
        panic!("a Command the seam had used started its next child suspended");
    }
}

/// A job of the test's own with kill-on-close, allowing breakaway or not.
struct OuterJob(HANDLE);

impl OuterJob {
    fn new(breakaway_ok: bool) -> OuterJob {
        // SAFETY: an unnamed job with default security.
        let job = unsafe { CreateJobObjectW(std::ptr::null(), std::ptr::null()) };
        assert!(
            !job.is_null(),
            "CreateJobObjectW: {}",
            std::io::Error::last_os_error()
        );
        // SAFETY: all-zero is the documented "no limits" value.
        let mut limits: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = unsafe { std::mem::zeroed() };
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
            | if breakaway_ok {
                JOB_OBJECT_LIMIT_BREAKAWAY_OK
            } else {
                0
            };
        // SAFETY: `limits` is live and its size is passed with it.
        let set = unsafe {
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                std::ptr::addr_of!(limits).cast(),
                std::mem::size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        };
        assert_ne!(
            set,
            0,
            "SetInformationJobObject: {}",
            std::io::Error::last_os_error()
        );
        OuterJob(job)
    }

    fn hold(&self, child: &Child) {
        let process: HANDLE = child.as_raw_handle();
        // SAFETY: both handles are live.
        let assigned = unsafe { AssignProcessToJobObject(self.0, process) };
        assert_ne!(
            assigned,
            0,
            "the test could not put its helper in a job: {}",
            std::io::Error::last_os_error()
        );
    }

    /// Closes the job, which ends every process still in it.
    fn close(self) {
        // SAFETY: the handle was made by `new` and is closed once.
        unsafe { CloseHandle(self.0) };
    }
}

/// `waylode open` is run from a terminal that may itself be inside someone's
/// job. Where that job allows breakaway the app it starts leaves it; where it
/// does not, the app must still start, inside it.
#[test]
fn spawn_detached_escapes_a_job_that_allows_it_and_still_starts_in_one_that_does_not() {
    for breakaway_ok in [true, false] {
        let fixture = Fixture::new();
        let job = OuterJob::new(breakaway_ok);
        // The detacher does nothing until told, so it is in the job before it
        // spawns anything.
        let detacher = fixture.start("role_detacher", "", "");
        job.hold(&detacher);
        let detacher = Held::owning(detacher, "the detacher");
        publish(fixture.path(), "go", "");
        let pids = fixture.pids("detached");
        let detached = Held::open(pids[0], "the detached child");
        job.close();
        detacher.must_die("the job it was in closed", &fixture);
        if breakaway_ok {
            detached.must_survive("the job allowed breakaway and it asked to leave", &fixture);
        } else {
            detached.must_die(
                "the job forbade breakaway, so it was started inside it (and it did start)",
                &fixture,
            );
        }
    }
}

/// A PTY session's shell is assigned to a kill-on-close Job Object without
/// breakaway immediately after spawn. When the owner crashes, the kernel closes
/// the job handle and ends the shell, console-attached grandchildren, and
/// detached grandchildren alike.
#[test]
fn conpty_owner_death_ends_console_clients_and_detached_grandchildren() {
    let fixture = Fixture::new();
    let mut owner = fixture.start("role_pty_owner", "", "");
    let pids = fixture.pids("pty-pids");
    assert_eq!(pids.len(), 3, "pty-pids: {pids:?}");
    let shell = Held::open(pids[0], "the PTY child");
    let attached = Held::open(pids[1], "the console-attached grandchild");
    let detached = Held::open(pids[2], "the detached grandchild");
    crash(&mut owner);
    shell.must_die("the pseudoconsole's owner was killed", &fixture);
    attached.must_die(
        "it shared the pseudoconsole whose owner was killed",
        &fixture,
    );
    detached.must_die(
        "the session Job Object closed when the PTY owner died",
        &fixture,
    );
}

/// Closing a PTY session cleanly terminates the shell, console-attached
/// grandchildren, and detached grandchildren even while the owner process stays
/// alive.
#[test]
fn conpty_session_close_ends_console_clients_and_detached_grandchildren() {
    let fixture = Fixture::new();
    let mut owner = fixture.start("role_pty_owner", "close", "");
    let pids = fixture.pids("pty-pids");
    assert_eq!(pids.len(), 3, "pty-pids: {pids:?}");
    let shell = Held::open(pids[0], "the PTY child");
    let attached = Held::open(pids[1], "the console-attached grandchild");
    let detached = Held::open(pids[2], "the detached grandchild");
    publish(fixture.path(), "go", "");
    let _ = fixture.read("closed");
    shell.must_die("the PTY session was closed", &fixture);
    attached.must_die("the PTY session was closed", &fixture);
    detached.must_die(
        "closing the PTY session terminated its Job Object",
        &fixture,
    );
    crash(&mut owner);
}

/// When an outer Windows Job Object forbids nesting, a PTY session still runs
/// and records the uncontained spawn in `procguard::containment()`.
#[test]
fn conpty_runs_uncontained_when_outer_job_forbids_nesting() {
    let fixture = Fixture::new();
    let mut owner = fixture.start("role_pty_owner", "no-room", "");
    let report = fixture.read("report");
    let _ = owner.wait();
    assert!(
        report.contains("alive=true"),
        "the PTY child should still run when nesting is forbidden: {report}"
    );
    assert!(
        report.contains("job_none=true"),
        "PtyJob::contain_pid should return None when nesting is forbidden: {report}"
    );
    assert!(
        report.contains("uncontained=1"),
        "the uncontained PTY spawn should be recorded in LEDGER: {report}"
    );
}
