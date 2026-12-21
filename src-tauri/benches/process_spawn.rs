// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What making every child killable costs per spawn.
//!
//! Run with `cargo bench --bench process_spawn` (or `-- --smoke` for CI). Uses
//! the shared harness in `benches/common/mod.rs` for `--smoke`, full mode, and
//! schema-1 JSON output (`--json <path>` / `GITPULSE_BENCH_JSON_DIR`).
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
//! `/usr/bin/true` is the subject: the point is to measure the spawn, not the
//! program.

mod common;

#[cfg(unix)]
use common::{interleave, Case, Report, Sample};
#[cfg(unix)]
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::time::Instant;
#[cfg(unix)]
use waylode_lib::procguard::LockedSpawn;

#[cfg(unix)]
const FULL_SAMPLES: usize = 7;
#[cfg(unix)]
const FULL_WARMUP: usize = 2;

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
fn spawn_and_reap(cmd: &mut Command) -> u64 {
    let mut child = cmd.spawn_locked().expect("spawn");
    let status = child.wait().expect("wait");
    u64::from(status.success())
}

#[cfg(unix)]
fn main() {
    use std::os::unix::process::CommandExt;

    let mut report = Report::new("process_spawn");
    let samples = report.opts.samples(FULL_SAMPLES);
    let warmup = report.opts.warmup(FULL_WARMUP);

    let basic_rows = interleave(
        vec![
            Case::new("plain spawn (no process group)", || {
                let mut cmd = trivial();
                let started = Instant::now();
                let ok = spawn_and_reap(&mut cmd);
                Sample::default()
                    .elapsed(started.elapsed())
                    .counter("reaped", ok)
            })
            .ungated(),
            Case::new("process_group(0) [procguard]", || {
                let mut cmd = trivial();
                cmd.process_group(0);
                let started = Instant::now();
                let ok = spawn_and_reap(&mut cmd);
                Sample::default()
                    .elapsed(started.elapsed())
                    .counter("reaped", ok)
            })
            .ungated(),
            Case::new("pre_exec setpgid [slow]", || {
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
                let ok = spawn_and_reap(&mut cmd);
                Sample::default()
                    .elapsed(started.elapsed())
                    .counter("reaped", ok)
            })
            .ungated(),
            Case::new("process_group(0) + pre_exec fchdir [admission]", || {
                let mut cmd = trivial();
                cmd.process_group(0);
                let dir = std::fs::File::open("/").expect("pin /");
                // SAFETY: `fchdir` is async-signal-safe and the closure touches
                // no shared memory; the descriptor stays open until exec.
                unsafe {
                    cmd.pre_exec(move || {
                        if libc::fchdir(std::os::fd::AsRawFd::as_raw_fd(&dir)) != 0 {
                            return Err(std::io::Error::last_os_error());
                        }
                        Ok(())
                    });
                }
                let started = Instant::now();
                let ok = spawn_and_reap(&mut cmd);
                Sample::default()
                    .elapsed(started.elapsed())
                    .counter("reaped", ok)
            })
            .ungated(),
        ],
        samples,
        warmup,
    );
    report.extend(basic_rows);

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
                let ok = spawn_and_reap(&mut cmd);
                Sample::default()
                    .elapsed(started.elapsed())
                    .counter("reaped", ok)
            })
            .ungated(),
            Case::new("changed PATH + absolute executable", || {
                let mut cmd = build("/usr/bin/true");
                let started = Instant::now();
                let ok = spawn_and_reap(&mut cmd);
                Sample::default()
                    .elapsed(started.elapsed())
                    .counter("reaped", ok)
            })
            .ungated(),
        ],
        samples,
        warmup,
    );
    report.extend(path_rows);
    std::hint::black_box(&resident);

    #[cfg(target_os = "macos")]
    {
        let (recorded_git, unrecorded_git) = git_binaries(&cwd, samples, warmup);
        report.extend(recorded_git);
        report.extend_unrecorded(unrecorded_git);
        report.extend(background_band(&resident, samples, warmup));
    }
    drop(resident);
    // Again with nothing held, the cheapest `fork` this process can make.
    #[cfg(target_os = "macos")]
    report.extend(background_band(&[], samples, warmup));

    report.finish();
}

/// What a spawn costs a child that must run in the macOS background band, and
/// what each way of putting it there costs.
#[cfg(target_os = "macos")]
fn background_band(resident: &[u8], samples: usize, warmup: usize) -> Vec<common::Row> {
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
            let status = match registration {
                Some(registration) => registration.reap(|| child.wait()),
                None => child.wait(),
            };
            let total_ns = started.elapsed().as_nanos() as f64;
            let ok = u64::from(status.map_or(false, |s| s.success()));
            Sample::default()
                .elapsed(spawned)
                .counter("reaped", ok)
                .metric("total_ns", total_ns)
        };

    interleave(
        vec![
            Case::new(
                format!("bg_band {mib} MiB: procguard::spawn [foreground]"),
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
            )
            .ungated(),
            Case::new(
                format!("bg_band {mib} MiB: process_group(0) + setpriority [bare]"),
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
                format!("bg_band {mib} MiB: procguard::spawn_background [pre_exec]"),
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

/// Apple's `/usr/bin/git` against optional host binaries. `/usr/bin/git` is
/// recorded in the baseline JSON; optional host-specific paths (Homebrew, Xcode)
/// are returned as unrecorded rows so baselines never break across machines.
#[cfg(target_os = "macos")]
fn git_binaries(
    cwd: &std::path::Path,
    samples: usize,
    warmup: usize,
) -> (Vec<common::Row>, Vec<common::Row>) {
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

    let mut cases = Vec::with_capacity(candidates.len());
    for program in &candidates {
        let cwd = cwd.to_path_buf();
        let prog = (*program).to_string();
        cases.push(
            Case::new(format!("git rev-parse HEAD ({prog})"), move || {
                let mut cmd = Command::new(&prog);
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
                assert!(out.status.success(), "{prog} rev-parse HEAD failed");
                Sample::default().elapsed(elapsed).counter("ok", 1)
            })
            .ungated(),
        );
    }
    let rows = interleave(cases, samples, warmup);
    let mut recorded = Vec::new();
    let mut unrecorded = Vec::new();
    for row in rows {
        if row.name == "git rev-parse HEAD (/usr/bin/git)" {
            recorded.push(row);
        } else {
            unrecorded.push(row);
        }
    }
    (recorded, unrecorded)
}

#[cfg(not(unix))]
fn main() {
    // Windows has no process groups to ask for, so there is nothing here to
    // compare — and printing a row anyway would read like a measurement.
    println!("process groups are a Unix concept; nothing to measure on this platform");
}
