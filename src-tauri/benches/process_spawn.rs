//! What making every child killable costs per spawn.
//!
//! Run with `cargo bench --bench process_spawn`. Uses the shared harness in
//! `benches/common` (`--smoke`, `--json`, host-load snapshot, schema-1 JSON).
//!
//! `/usr/bin/true` is the subject: the point is to measure the spawn, not the
//! program.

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

    report.extend(interleave(
        vec![
            Case::new("plain spawn (no process group)", || {
                let mut cmd = trivial();
                let started = Instant::now();
                spawn_and_reap(&mut cmd);
                Sample::default()
                    .elapsed(started.elapsed())
                    .counter("spawns", 1)
            })
            .ungated(),
            Case::new("process_group(0) [what procguard does]", || {
                let mut cmd = trivial();
                cmd.process_group(0);
                let started = Instant::now();
                spawn_and_reap(&mut cmd);
                Sample::default()
                    .elapsed(started.elapsed())
                    .counter("spawns", 1)
            })
            .ungated(),
            Case::new("pre_exec setpgid [the slow spelling]", || {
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
                let started = Instant::now();
                spawn_and_reap(&mut cmd);
                Sample::default()
                    .elapsed(started.elapsed())
                    .counter("spawns", 1)
            })
            .ungated(),
            Case::new("process_group(0) + pre_exec fchdir [admission]", || {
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
                let started = Instant::now();
                spawn_and_reap(&mut cmd);
                Sample::default()
                    .elapsed(started.elapsed())
                    .counter("spawns", 1)
            })
            .ungated(),
        ],
        samples,
        warmup,
    ));

    // Match the GUI's actual Git launch shape. Keep the parent resident so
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
    report.extend(interleave(
        vec![
            Case::new("changed PATH + bare executable", || {
                let mut cmd = build("true");
                let started = Instant::now();
                spawn_and_reap(&mut cmd);
                Sample::default()
                    .elapsed(started.elapsed())
                    .counter("spawns", 1)
            })
            .ungated(),
            Case::new("changed PATH + absolute executable", || {
                let mut cmd = build("/usr/bin/true");
                let started = Instant::now();
                spawn_and_reap(&mut cmd);
                Sample::default()
                    .elapsed(started.elapsed())
                    .counter("spawns", 1)
            })
            .ungated(),
        ],
        samples,
        warmup,
    ));
    std::hint::black_box(&resident);

    #[cfg(target_os = "macos")]
    {
        report.extend_unrecorded(git_binaries(&cwd, samples, warmup));
        report.extend(background_band(&resident, "128 MiB", samples, warmup));
    }
    drop(resident);
    #[cfg(target_os = "macos")]
    report.extend(background_band(&[], "0 MiB", samples, warmup));

    report.finish();
}

#[cfg(target_os = "macos")]
fn background_band(
    resident: &[u8],
    label: &str,
    samples: usize,
    warmup: usize,
) -> Vec<common::Row> {
    use common::{interleave, Case, Sample};
    use std::os::unix::process::CommandExt;
    use waylode_lib::procguard;

    std::hint::black_box(resident);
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
            let _ = match registration {
                Some(registration) => registration.reap(|| child.wait()),
                None => child.wait(),
            };
            let total = started.elapsed();
            Sample::default()
                .elapsed(spawned)
                .counter("spawns", 1)
                .metric("total_us", total.as_secs_f64() * 1e6)
        };

    interleave(
        vec![
            Case::new(format!("bg band ({label}): procguard::spawn"), move || {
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
            })
            .ungated(),
            Case::new(
                format!("bg band ({label}): setpriority after [bare]"),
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
                                || std::io::Error::last_os_error().raw_os_error()
                                    == Some(libc::ESRCH)
                        );
                        (child, None)
                    })
                },
            )
            .ungated(),
            Case::new(
                format!("bg band ({label}): procguard::spawn_background"),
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
            )
            .ungated(),
        ],
        samples,
        warmup,
    )
}

#[cfg(target_os = "macos")]
fn git_binaries(cwd: &std::path::Path, samples: usize, warmup: usize) -> Vec<common::Row> {
    use common::{interleave, Case, Sample};

    let candidates: Vec<&'static str> = [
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
        return Vec::new();
    }
    let cwd = cwd.to_path_buf();
    let cases = candidates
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
                Sample::default().elapsed(elapsed).counter("spawns", 1)
            })
            .ungated()
        })
        .collect();
    interleave(cases, (samples / 2).max(1), (warmup / 4).max(1))
}

#[cfg(not(unix))]
fn main() {
    let mut report = common::Report::new("process_spawn");
    report.note("process groups are a Unix concept; nothing to measure on this platform");
    report.push(common::measure(
        common::Case::new("unsupported platform", || common::Sample::default()).ungated(),
        1,
        0,
    ));
    report.finish();
}
