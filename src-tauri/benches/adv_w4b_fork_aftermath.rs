//! Adversarial bench for lane W4b: what a background `fork` costs the NEXT
//! foreground spawn, and how the background spawn scales with the parent's
//! resident size.
//!
//! `cargo bench --bench adv_w4b_fork_aftermath`. Uses the shared harness in
//! `benches/common` (`--smoke`, `--json`, host-load snapshot, schema-1 JSON).
//! On non-macOS hosts, records a foreground `procguard::spawn` control row so
//! all 24 `[[bench]]` targets emit valid schema-1 reports on every runner class.

mod common;

#[cfg(target_os = "macos")]
fn main() {
    use common::{interleave, Case, Report, Sample};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use waylode_lib::procguard;

    const ROUNDS: usize = 400;
    const WARMUP: usize = 30;
    let mib: usize = std::env::var("ADV_RESIDENT_MIB")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(128);
    let no_bg = std::env::var_os("ADV_NO_BG").is_some();
    let resident = vec![7u8; mib * 1024 * 1024];
    std::hint::black_box(&resident);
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

    if let Some(threads) = std::env::var("ADV_CONTEND")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
    {
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut waits = Vec::with_capacity(ROUNDS);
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
            for _ in 0..ROUNDS {
                waits.push(spawn_timed(false));
                std::thread::sleep(Duration::from_millis(2));
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        waits.sort_unstable();
        println!(
            "\nforeground spawn call beside {threads} threads of background spawns, {} entries, {mib} MiB held\n\
             min {:.3?}  p50 {:.3?}  p95 {:.3?}  max {:.3?}  ({} background spawns completed)",
            entries,
            waits[0],
            waits[waits.len() / 2],
            waits[waits.len() * 95 / 100],
            waits[waits.len() - 1],
            background_spawns.load(std::sync::atomic::Ordering::Relaxed)
        );
        return;
    }

    let mut report = Report::new("adv_w4b_fork_aftermath");
    let rounds = report.opts.samples(ROUNDS);
    let warmup = report.opts.warmup(WARMUP);
    report.note(format!(
        "resident={mib} MiB, vm_entries={entries}, no_bg={no_bg}"
    ));

    report.extend(interleave(
        vec![
            Case::new("fg after fg", || {
                spawn_timed(false);
                let elapsed = spawn_timed(false);
                Sample::default().elapsed(elapsed).counter("spawns", 1)
            })
            .ungated(),
            Case::new("fg after bg", || {
                let _ = spawn_timed(true);
                let elapsed = spawn_timed(false);
                Sample::default().elapsed(elapsed).counter("spawns", 1)
            })
            .ungated(),
            Case::new("fg after bg, 5 ms later", || {
                let _ = spawn_timed(true);
                std::thread::sleep(Duration::from_millis(5));
                let elapsed = spawn_timed(false);
                Sample::default().elapsed(elapsed).counter("spawns", 1)
            })
            .ungated(),
            Case::new("bg spawn call", || {
                let elapsed = spawn_timed(true);
                Sample::default().elapsed(elapsed).counter("spawns", 1)
            })
            .ungated(),
        ],
        rounds,
        warmup,
    ));

    std::hint::black_box(&resident);
    report.finish();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    use common::{measure, Case, Report, Sample};
    use std::process::{Command, Stdio};
    use std::time::Instant;
    use waylode_lib::procguard;

    let mut report = Report::new("adv_w4b_fork_aftermath");
    let rounds = report.opts.samples(30);
    let warmup = report.opts.warmup(5);
    report.note("the background band exists on macOS only; recording foreground procguard::spawn control row");

    report.push(measure(
        Case::new("fg spawn (non-macos control)", || {
            let mut cmd = Command::new("/usr/bin/true");
            cmd.stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            let started = Instant::now();
            let (mut child, registration) =
                procguard::spawn(&mut cmd, "bench", procguard::Ownership::Owned).expect("spawn");
            let elapsed = started.elapsed();
            let _ = registration.reap(|| child.wait());
            Sample::default().elapsed(elapsed).counter("spawns", 1)
        })
        .ungated(),
        rounds,
        warmup,
    ));

    report.finish();
}
