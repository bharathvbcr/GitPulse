//! Adversarial bench for lane W4b: what a background `fork` costs the NEXT
//! foreground spawn, and how the background spawn scales with the parent's
//! resident size.
//!
//! `cargo bench --bench adv_w4b_fork_aftermath` (macOS only; the rest prints why
//! there is nothing to measure). `ADV_RESIDENT_MIB` sets the block the parent
//! holds (default 128); `ADV_VM_ENTRIES` adds that many unmergeable regions;
//! `ADV_NO_BG` makes every "background" spawn a plain
//! foreground one, the control for whether the fork is what slows the rest.
//!
//! Rounds are interleaved, one of each per round, so drift hits every series
//! alike. Every series times only the `procguard::spawn` call of a foreground
//! `/usr/bin/true` (what holds the process-wide inheritance lock):
//!
//! * `fg after fg`: a foreground spawn right after a foreground spawn.
//! * `fg after bg`: a foreground spawn right after a background child (a `fork`
//!   of this process) was spawned and reaped.
//! * `fg after bg, 5 ms later`: the same with a pause between them, to see
//!   whether the cost is a transient of the fork.
//! * `bg`: the background spawn call itself.

#[cfg(unix)]
mod common;

#[cfg(unix)]
fn main() {
    use common::{interleave, Case, Report, Sample};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use waylode_lib::procguard;

    const ROUNDS: usize = 400;
    const WARMUP: usize = 30;

    let mut report = Report::new("adv_w4b_fork_aftermath");
    let rounds = report.opts.samples(ROUNDS);
    let warmup = report.opts.warmup(WARMUP);
    let mib: usize = std::env::var("ADV_RESIDENT_MIB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(128);
    // With `ADV_NO_BG` set the background spawns are replaced by foreground
    // ones: the same binary and the same schedule of spawns, with no fork.
    let no_bg = std::env::var_os("ADV_NO_BG").is_some();
    let resident = vec![7u8; mib * 1024 * 1024];
    std::hint::black_box(&resident);
    // `ADV_VM_ENTRIES` separate 16 KiB regions, each followed by a PROT_NONE
    // guard page so the kernel cannot merge them: `fork` copies the address
    // space entry by entry, and a GUI process has thousands (frameworks,
    // allocator zones, thread stacks) where one big block is a single entry.
    let entries: usize = std::env::var("ADV_VM_ENTRIES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(0);
    let mut fragments = Vec::with_capacity(entries);
    for _ in 0..entries {
        // SAFETY: anonymous private mappings, never unmapped before exit; the
        // first page of each is written so it is resident.
        unsafe {
            let size = 5 * 4096;
            let p = libc::mmap(
                std::ptr::null_mut(),
                size,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_ANON | libc::MAP_PRIVATE,
                -1,
                0,
            );
            assert_ne!(p, libc::MAP_FAILED);
            std::ptr::write_volatile(p.cast::<u8>(), 1);
            libc::mprotect(p.cast::<u8>().add(4 * 4096).cast(), 4096, libc::PROT_NONE);
            fragments.push(p as usize);
        }
    }
    std::hint::black_box(&fragments);

    report.note(format!(
        "resident={mib} MiB, vm_entries={entries}, no_bg={no_bg}, background_band={}",
        cfg!(target_os = "macos")
    ));

    let trivial = || {
        let mut cmd = Command::new("/usr/bin/true");
        cmd.stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        cmd
    };
    let spawn_timed = |background: bool| -> Duration {
        let mut cmd = trivial();
        let started = Instant::now();
        let (mut child, registration) = if background && !no_bg {
            procguard::spawn_background(&mut cmd, "bench", waylode_lib::procguard::Ownership::Owned)
        } else {
            procguard::spawn(&mut cmd, "bench", waylode_lib::procguard::Ownership::Owned)
        }
        .expect("spawn");
        let spawned = started.elapsed();
        let _ = registration.reap(|| child.wait());
        spawned
    };

    // `ADV_CONTEND=n`: n threads spawn background children back to back while
    // this thread times the whole `procguard::spawn` call of a foreground
    // child (lock wait included), the latency a user action sees when it
    // starts a git command beside background work.
    if let Some(threads) = std::env::var("ADV_CONTEND")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut waits = Vec::with_capacity(rounds);
        let background_spawns = std::sync::atomic::AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..threads {
                scope.spawn(|| {
                    while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                        spawn_timed(true);
                        background_spawns.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    }
                });
            }
            std::thread::sleep(Duration::from_millis(200));
            for _ in 0..rounds {
                waits.push(spawn_timed(false));
                std::thread::sleep(Duration::from_millis(2));
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        waits.sort_unstable();
        let ns: Vec<u64> = waits
            .iter()
            .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
            .collect();
        report.note(format!(
            "contended beside {threads} background threads ({} background spawns completed)",
            background_spawns.load(std::sync::atomic::Ordering::Relaxed)
        ));
        report.push(common::Row {
            name: format!("fg contended ({threads} threads)"),
            time_gated: true,
            gated_metrics: Vec::new(),
            ns,
            counters: std::collections::BTreeMap::from([("spawns", 1)]),
            metrics: std::collections::BTreeMap::new(),
            metric_ranges: std::collections::BTreeMap::new(),
            metric_samples: std::collections::BTreeMap::new(),
        });
        report.finish();
        std::hint::black_box(&resident);
        return;
    }

    let rows = interleave(
        vec![
            Case::new("fg after fg", || {
                spawn_timed(false);
                let elapsed = spawn_timed(false);
                Sample::default().counter("spawns", 1).elapsed(elapsed)
            }),
            Case::new("bg spawn call", || {
                let elapsed = spawn_timed(true);
                Sample::default().counter("spawns", 1).elapsed(elapsed)
            }),
            Case::new("fg after bg", || {
                spawn_timed(true);
                let elapsed = spawn_timed(false);
                Sample::default().counter("spawns", 1).elapsed(elapsed)
            }),
            Case::new("fg after bg, 5 ms later", || {
                spawn_timed(true);
                std::thread::sleep(Duration::from_millis(5));
                let elapsed = spawn_timed(false);
                Sample::default().counter("spawns", 1).elapsed(elapsed)
            }),
        ],
        rounds,
        warmup,
    );
    report.extend(rows);
    report.finish();
    std::hint::black_box(&resident);
}

#[cfg(not(unix))]
fn main() {
    println!("process groups are a Unix concept; nothing to measure here");
}
