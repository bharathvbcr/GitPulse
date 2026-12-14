//! What making every child killable costs per spawn.
//!
//! Run with `cargo bench --bench process_spawn`. Deliberately not Criterion,
//! for the reasons `mcp_protocol.rs` gives; every row reports p50 and p95
//! because the interesting failure here is a tail, not a mean.
//!
//! `src/procguard` puts each child in a process group of its own so a signal
//! or a `process::exit` can take it down. There are two ways to ask for that,
//! and they are not equally priced:
//!
//! * `CommandExt::pre_exec` running `setpgid(0, 0)` by hand. Any `pre_exec`
//!   closure disqualifies the command from the standard library's
//!   `posix_spawn` fast path, so the child is produced by `fork` + `exec` of a
//!   process holding the parent's whole address space.
//! * `CommandExt::process_group(0)`, which the standard library forwards to
//!   `posix_spawnattr_setpgroup` and keeps the fast path.
//!
//! Same syscall, same result. This measures the difference, because it is paid
//! on every `git` GitPulse runs — and `run_bounded_capped` is the single seam
//! all of them go through. Measured on an M-series Mac across four runs,
//! `process_group(0)` sat within noise of a plain spawn (-26% to +4%, which is
//! this machine's spread) while `pre_exec` was slower every single time, by
//! +35% to +95%.
//!
//! `/usr/bin/true` is the subject: the point is to measure the spawn, not the
//! program.

// Everything below the doc comment measures process groups, which only exist
// on Unix; the `not(unix)` main prints why there is nothing to measure and
// touches none of it. Ungated, all of it is dead code on Windows and fails
// clippy's `-D warnings` there.
#[cfg(unix)]
mod common;

#[cfg(unix)]
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::time::Instant;
#[cfg(unix)]
use waylode_lib::procguard::LockedSpawn;

#[cfg(unix)]
const SAMPLES: usize = 200;
#[cfg(unix)]
const WARMUP: usize = 20;

#[cfg(unix)]
fn trivial() -> Command {
    let mut cmd = Command::new("/usr/bin/true");
    cmd.stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    cmd
}

/// One spawn plus its `wait`, so nothing accumulates as a zombie between
/// samples and every row measures the same amount of work.
#[cfg(unix)]
fn spawn_and_reap(cmd: &mut Command) {
    let mut child = cmd.spawn_locked().expect("spawn");
    let _ = child.wait();
}

#[cfg(unix)]
fn main() {
    use common::{interleave, Case, Report, Sample};
    use std::os::unix::process::CommandExt;

    let mut report = Report::new("process_spawn");
    let samples = report.opts.samples(SAMPLES);
    let warmup = report.opts.warmup(WARMUP);

    let spawn_case =
        |name: &'static str, mut build: Box<dyn FnMut() -> Command>| -> Case<'static> {
            Case::new(name, move || {
                let mut cmd = build();
                let started = Instant::now();
                spawn_and_reap(&mut cmd);
                Sample::default().elapsed(started.elapsed())
            })
        };

    let rows = interleave(
        vec![
            spawn_case("plain spawn (no process group)", Box::new(trivial)),
            spawn_case(
                "process_group(0)  [what procguard does]",
                Box::new(|| {
                    let mut cmd = trivial();
                    cmd.process_group(0);
                    cmd
                }),
            ),
            spawn_case(
                "pre_exec setpgid  [the slow spelling]",
                Box::new(|| {
                    let mut cmd = trivial();
                    // SAFETY: the closure calls only `setpgid`, which is
                    // async-signal-safe, and touches no shared memory.
                    unsafe {
                        cmd.pre_exec(|| {
                            if libc::setpgid(0, 0) != 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                            Ok(())
                        });
                    }
                    cmd
                }),
            ),
            // What process admission now costs. `repository_trust::check_command`
            // re-anchors the child onto a pinned descriptor, because
            // `current_dir` stores a path the OS resolves again at spawn and a
            // substituted component would otherwise run the child in a checkout
            // that was never approved. `fchdir` is cheap; the price is the
            // `pre_exec` closure itself, which is the row above measured again on
            // the syscall admission actually makes.
            spawn_case(
                "process_group(0) + pre_exec fchdir  [admission]",
                Box::new(|| {
                    let mut cmd = trivial();
                    cmd.process_group(0);
                    let dir = std::fs::File::open("/").expect("pin /");
                    // SAFETY: `fchdir` is async-signal-safe and the closure touches no
                    // shared memory; the descriptor stays open until exec.
                    unsafe {
                        cmd.pre_exec(move || {
                            if libc::fchdir(std::os::fd::AsRawFd::as_raw_fd(&dir)) != 0 {
                                return Err(std::io::Error::last_os_error());
                            }
                            Ok(())
                        });
                    }
                    cmd
                }),
            ),
        ],
        samples,
        warmup,
    );
    report.extend(rows);

    // Match the GUI's actual Git launch shape. A changed PATH with a bare
    // executable also disqualifies Rust's posix_spawn path, even with the
    // declarative process_group spelling above. Keep the parent resident so
    // the benchmark includes fork's address-space cost.
    let resident = vec![7u8; 128 * 1024 * 1024];
    std::hint::black_box(&resident);
    let cwd = std::env::current_dir().expect("cwd");
    let build = |program: &str| {
        let mut cmd = Command::new(program);
        cmd.current_dir(&cwd)
            .env("PATH", "/usr/bin:/bin")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        cmd
    };
    let path_rows = interleave(
        vec![
            Case::new("changed PATH + bare executable", || {
                let mut cmd = build("true");
                let started = Instant::now();
                spawn_and_reap(&mut cmd);
                Sample::default().elapsed(started.elapsed())
            }),
            Case::new("changed PATH + absolute executable", || {
                let mut cmd = build("/usr/bin/true");
                let started = Instant::now();
                spawn_and_reap(&mut cmd);
                Sample::default().elapsed(started.elapsed())
            }),
        ],
        samples,
        warmup,
    );
    report.extend(path_rows);
    std::hint::black_box(&resident);

    #[cfg(target_os = "macos")]
    git_binaries(&cwd, &mut report);
    #[cfg(target_os = "macos")]
    background_band(&resident, &mut report);
    drop(resident);
    // Again with nothing held, the cheapest `fork` this process can make.
    #[cfg(target_os = "macos")]
    background_band(&[], &mut report);

    report.finish();
}

/// What a spawn costs a child that must run in the macOS background band, and
/// what each way of putting it there costs. Rows are interleaved, one spawn of
/// each per round, and `p50` + `mad` are recorded by the shared harness.
/// `spawn` is the time `spawn` itself holds the inheritance lock (every child
/// waits behind it); `total` adds the child's run and its reap.
///
/// Run twice: with the parent holding a 128 MiB resident block, because `fork`
/// copies the page tables of the process it runs in and a GUI process is far
/// larger than this one would otherwise be, and with nothing held.
#[cfg(target_os = "macos")]
fn background_band(resident: &[u8], report: &mut common::Report) {
    use common::{interleave, Case, Sample};
    use std::os::unix::process::CommandExt;
    use waylode_lib::procguard;

    std::hint::black_box(resident);
    let mib = resident.len() / (1024 * 1024);
    let trivial_in = |cmd: &mut Command| {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
    };
    let timed =
        |spawn: &mut dyn FnMut() -> (std::process::Child, Option<procguard::Registration>)| {
            let started = Instant::now();
            let (mut child, registration) = spawn();
            let spawned = started.elapsed();
            // Reaped through its registration when it has one, so the sweep that
            // runs when the registration drops never signals a pid already waited.
            let _ = match registration {
                Some(registration) => registration.reap(|| child.wait()),
                None => child.wait(),
            };
            Sample::default()
                .elapsed(spawned)
                .metric("total_us", started.elapsed().as_secs_f64() * 1e6)
        };
    let cases = vec![
        Case::new(
            format!("procguard::spawn ({mib} MiB)  [foreground, after a bg spawn]"),
            move || {
                timed(&mut || {
                    let mut cmd = Command::new("/usr/bin/true");
                    trivial_in(&mut cmd);
                    let (child, registration) = procguard::spawn(
                        &mut cmd,
                        "bench",
                        waylode_lib::procguard::Ownership::Owned,
                    )
                    .expect("spawn");
                    (child, Some(registration))
                })
            },
        ),
        Case::new(
            format!("process_group(0) + setpriority(pid) after ({mib} MiB)  [bare]"),
            move || {
                timed(&mut || {
                    let mut cmd = Command::new("/usr/bin/true");
                    trivial_in(&mut cmd);
                    cmd.process_group(0);
                    let child = cmd.spawn_locked().expect("spawn");
                    // SAFETY: a plain syscall on integers.
                    let rc = unsafe {
                        libc::setpriority(
                            libc::PRIO_DARWIN_PROCESS,
                            libc::id_t::from(child.id()),
                            libc::PRIO_DARWIN_BG,
                        )
                    };
                    assert!(
                        rc == 0
                            || std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                    );
                    (child, None)
                })
            },
        ),
        Case::new(
            format!("procguard::spawn_background ({mib} MiB)  [background, pre_exec]"),
            move || {
                timed(&mut || {
                    let mut cmd = Command::new("/usr/bin/true");
                    trivial_in(&mut cmd);
                    let (child, registration) = procguard::spawn_background(
                        &mut cmd,
                        "bench",
                        waylode_lib::procguard::Ownership::Owned,
                    )
                    .expect("spawn");
                    (child, Some(registration))
                })
            },
        ),
    ];
    let rows = interleave(
        cases,
        report.opts.samples(SAMPLES),
        report.opts.warmup(WARMUP),
    );
    report.extend(rows);
}

/// Apple's `/usr/bin/git` against the binaries `git_command` now picks past
/// it. Samples are interleaved — one spawn of each candidate per round — so
/// load that drifts during the run lands on every row alike instead of on
/// whichever ran last.
#[cfg(target_os = "macos")]
fn git_binaries(cwd: &std::path::Path, report: &mut common::Report) {
    use common::{interleave, Case, Sample};

    let candidates: Vec<&str> = [
        "/usr/bin/git",
        "/opt/homebrew/bin/git",
        "/usr/local/bin/git",
        "/Applications/Xcode.app/Contents/Developer/usr/bin/git",
        "/Library/Developer/CommandLineTools/usr/bin/git",
    ]
    .into_iter()
    .filter(|path| std::path::Path::new(path).is_file())
    .collect();
    if candidates.is_empty() {
        return;
    }
    let cwd = cwd.to_path_buf();
    let cases: Vec<Case<'_>> = candidates
        .into_iter()
        .map(|program| {
            let cwd = cwd.clone();
            Case::new(format!("git rev-parse HEAD ({program})"), move || {
                let mut cmd = Command::new(program);
                cmd.args(["-c", "core.quotepath=false", "rev-parse", "HEAD"])
                    .env("LC_ALL", "C")
                    .env("GIT_OPTIONAL_LOCKS", "0")
                    .env("GIT_TERMINAL_PROMPT", "0")
                    .current_dir(&cwd)
                    .stdin(Stdio::null())
                    .stdout(Stdio::piped())
                    .stderr(Stdio::piped());
                let started = Instant::now();
                let out = cmd.output_locked().expect("spawn git");
                let elapsed = started.elapsed();
                assert!(out.status.success(), "{program} rev-parse HEAD failed");
                Sample::default().elapsed(elapsed)
            })
        })
        .collect();
    let rows = interleave(
        cases,
        report.opts.samples(SAMPLES / 2),
        report.opts.warmup(WARMUP / 4),
    );
    report.extend(rows);
}

#[cfg(not(unix))]
fn main() {
    // Windows has no process groups to ask for, so there is nothing here to
    // compare — and printing a row anyway would read like a measurement.
    println!("process groups are a Unix concept; nothing to measure on this platform");
}
