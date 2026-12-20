// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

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
use std::process::{Command, Stdio};
#[cfg(unix)]
use std::time::{Duration, Instant};
#[cfg(unix)]
use waylode_lib::procguard::LockedSpawn;

#[cfg(unix)]
const SAMPLES: usize = 200;
#[cfg(unix)]
const WARMUP: usize = 20;

#[cfg(unix)]
struct Row {
    name: &'static str,
    p50: Duration,
    p95: Duration,
    worst: Duration,
}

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
fn measure(name: &'static str, mut build: impl FnMut() -> Command) -> Row {
    for _ in 0..WARMUP {
        spawn_and_reap(&mut build());
    }
    let mut samples = Vec::with_capacity(SAMPLES);
    for _ in 0..SAMPLES {
        let mut cmd = build();
        let started = Instant::now();
        spawn_and_reap(&mut cmd);
        samples.push(started.elapsed());
    }
    samples.sort_unstable();
    Row {
        name,
        p50: samples[samples.len() / 2],
        p95: samples[samples.len() * 95 / 100],
        worst: *samples.last().expect("samples"),
    }
}

#[cfg(unix)]
fn main() {
    use std::os::unix::process::CommandExt;

    let rows = vec![
        measure("plain spawn (no process group)", trivial),
        measure("process_group(0)  [what procguard does]", || {
            let mut cmd = trivial();
            cmd.process_group(0);
            cmd
        }),
        measure("pre_exec setpgid  [the slow spelling]", || {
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
        // What process admission now costs. `repository_trust::check_command`
        // re-anchors the child onto a pinned descriptor, because
        // `current_dir` stores a path the OS resolves again at spawn and a
        // substituted component would otherwise run the child in a checkout
        // that was never approved. `fchdir` is cheap; the price is the
        // `pre_exec` closure itself, which is the row above measured again on
        // the syscall admission actually makes.
        measure("process_group(0) + pre_exec fchdir  [admission]", || {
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
    ];

    println!("\n{SAMPLES} samples per row, {WARMUP} warmup\n");
    println!("{:<42}  {:>10}  {:>10}  {:>10}", "", "p50", "p95", "worst");
    let baseline = rows[0].p50;
    for row in &rows {
        println!(
            "{:<42}  {:>10.3?}  {:>10.3?}  {:>10.3?}   {:+.1}% vs plain",
            row.name,
            row.p50,
            row.p95,
            row.worst,
            (row.p50.as_secs_f64() / baseline.as_secs_f64() - 1.0) * 100.0
        );
    }
    println!();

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
    let bare = measure("changed PATH + bare executable", || build("true"));
    let resolved = measure("changed PATH + absolute executable", || {
        build("/usr/bin/true")
    });
    for row in [&bare, &resolved] {
        println!(
            "{:<42} p50={:.3?} p95={:.3?} worst={:.3?}",
            row.name, row.p50, row.p95, row.worst
        );
    }
    println!(
        "resolved p50 change: {:+.1}%",
        (resolved.p50.as_secs_f64() / bare.p50.as_secs_f64() - 1.0) * 100.0
    );
    std::hint::black_box(&resident);

    #[cfg(target_os = "macos")]
    git_binaries(&cwd);
    #[cfg(target_os = "macos")]
    background_band(&resident);
    drop(resident);
    // Again with nothing held, the cheapest `fork` this process can make.
    #[cfg(target_os = "macos")]
    background_band(&[]);
}

/// What a spawn costs a child that must run in the macOS background band, and
/// what each way of putting it there costs. Rows are interleaved, one spawn of
/// each per round, and `min` is the least load-sensitive figure on a shared
/// host. `spawn` is the time `spawn` itself holds the inheritance lock (every
/// child waits behind it); `total` adds the child's run and its reap.
///
/// * `procguard::spawn`: a foreground child through the production seam. It is
///   first in each round, so it always follows the previous round's
///   background spawn, and a spawn right after a background spawn is slower
///   than one after a foreground spawn. Read it as "foreground after a
///   background spawn", not as the foreground cost alone.
/// * `procguard::spawn_background`: a background child through the production
///   seam, which enters the band in a `pre_exec` hook before the exec and pays
///   for losing `std`'s `posix_spawn` fast path.
/// * `process_group(0) + setpriority(pid) after spawn`: the band applied from
///   the parent after the spawn, as it used to be, but bare: no registry and no
///   trust check. It kept the fast path and missed any child that exec'd at
///   once. The percentage column compares against this cheaper row, so it
///   overstates the cost of the fix; the cost against the old production path
///   is the base-vs-new comparison in the ft-b597add5 review.
///
/// Run twice: with the parent holding a 128 MiB resident block, because `fork`
/// copies the page tables of the process it runs in and a GUI process is far
/// larger than this one would otherwise be, and with nothing held.
#[cfg(target_os = "macos")]
fn background_band(resident: &[u8]) {
    use std::os::unix::process::CommandExt;
    use waylode_lib::procguard;

    std::hint::black_box(resident);
    let trivial_in = |cmd: &mut Command| {
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
    };
    type Round<'a> = Box<dyn FnMut() -> (Duration, Duration) + 'a>;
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
            (spawned, started.elapsed())
        };
    let mut rows: Vec<(&str, Round)> = vec![
        (
            "procguard::spawn  [foreground, after a bg spawn]",
            Box::new(|| {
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
            }),
        ),
        (
            "process_group(0) + setpriority(pid) after  [bare]",
            Box::new(|| {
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
            }),
        ),
        (
            "procguard::spawn_background  [background, pre_exec]",
            Box::new(|| {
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
            }),
        ),
    ];
    for (_, round) in rows.iter_mut() {
        for _ in 0..WARMUP {
            round();
        }
    }
    let mut samples: Vec<Vec<(Duration, Duration)>> = vec![Vec::with_capacity(SAMPLES); rows.len()];
    for _ in 0..SAMPLES {
        for (index, (_, round)) in rows.iter_mut().enumerate() {
            samples[index].push(round());
        }
    }
    println!(
        "\nbackground-band spawn cost, {SAMPLES} interleaved rounds, {} MiB held by the parent\n",
        resident.len() / (1024 * 1024)
    );
    println!(
        "{:<56}  {:>10}  {:>10}  {:>10}  {:>10}",
        "", "spawn min", "spawn p50", "total min", "total p50"
    );
    let figures = |pick: fn(&(Duration, Duration)) -> Duration, row: &[(Duration, Duration)]| {
        let mut sorted: Vec<Duration> = row.iter().map(pick).collect();
        sorted.sort_unstable();
        (sorted[0], sorted[sorted.len() / 2])
    };
    let (old_min, old_p50) = figures(|s| s.0, &samples[1]);
    for ((name, _), row) in rows.iter().zip(&samples) {
        let (spawn_min, spawn_p50) = figures(|s| s.0, row);
        let (total_min, total_p50) = figures(|s| s.1, row);
        println!(
            "{:<56}  {:>10.3?}  {:>10.3?}  {:>10.3?}  {:>10.3?}   spawn min {:+.1}% / p50 {:+.1}% vs bare setpriority",
            name,
            spawn_min,
            spawn_p50,
            total_min,
            total_p50,
            (spawn_min.as_secs_f64() / old_min.as_secs_f64() - 1.0) * 100.0,
            (spawn_p50.as_secs_f64() / old_p50.as_secs_f64() - 1.0) * 100.0
        );
    }
    println!();
}

/// Apple's `/usr/bin/git` against the binaries `git_command` now picks past
/// it. Samples are interleaved — one spawn of each candidate per round — so
/// load that drifts during the run lands on every row alike instead of on
/// whichever ran last; `min` is reported because it is the least
/// load-sensitive figure on a shared host.
#[cfg(target_os = "macos")]
fn git_binaries(cwd: &std::path::Path) {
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
    // The environment `git_command` gives every child. `LC_ALL=C` is not
    // incidental here: without it Homebrew's git initialises gettext from its
    // own `libintl`, and measured that way it looked barely faster than the
    // shim — a cost the app never pays.
    let spawn = |program: &str| {
        let mut cmd = Command::new(program);
        cmd.args(["-c", "core.quotepath=false", "rev-parse", "HEAD"])
            .env("LC_ALL", "C")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .env("GIT_TERMINAL_PROMPT", "0")
            .current_dir(cwd)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        let out = cmd.output_locked().expect("spawn git");
        assert!(out.status.success(), "{program} rev-parse HEAD failed");
    };
    for program in &candidates {
        for _ in 0..WARMUP / 4 {
            spawn(program);
        }
    }
    let mut samples: Vec<Vec<Duration>> = vec![Vec::with_capacity(SAMPLES); candidates.len()];
    for _ in 0..SAMPLES / 2 {
        for (index, program) in candidates.iter().enumerate() {
            let started = Instant::now();
            spawn(program);
            samples[index].push(started.elapsed());
        }
    }
    println!(
        "\n`git rev-parse HEAD`, {} interleaved rounds\n",
        SAMPLES / 2
    );
    println!("{:<58}  {:>10}  {:>10}  {:>10}", "", "min", "p50", "p95");
    let shim_p50 = {
        let mut shim = samples[0].clone();
        shim.sort_unstable();
        shim[shim.len() / 2]
    };
    for (program, mut row) in candidates.iter().zip(samples) {
        row.sort_unstable();
        let p50 = row[row.len() / 2];
        println!(
            "{:<58}  {:>10.3?}  {:>10.3?}  {:>10.3?}   {:+.1}% p50 vs /usr/bin/git",
            program,
            row[0],
            p50,
            row[row.len() * 95 / 100],
            (p50.as_secs_f64() / shim_p50.as_secs_f64() - 1.0) * 100.0
        );
    }
    println!();
}

#[cfg(not(unix))]
fn main() {
    // Windows has no process groups to ask for, so there is nothing here to
    // compare — and printing a row anyway would read like a measurement.
    println!("process groups are a Unix concept; nothing to measure on this platform");
}
