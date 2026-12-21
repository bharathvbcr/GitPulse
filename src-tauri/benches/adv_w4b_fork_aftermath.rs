// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Adversarial bench for lane W4b: what a background `fork` costs the NEXT
//! foreground spawn, and how the background spawn scales with the parent's
//! resident size.
//!
//! `cargo bench --bench adv_w4b_fork_aftermath` (macOS only; on non-macOS
//! platforms this prints why there is nothing to measure and exits 0 without
//! writing a JSON report). Uses `benches/common/mod.rs` for `--smoke`, full
//! mode, and schema-1 JSON output (`--json <path>` / `GITPULSE_BENCH_JSON_DIR`).
//!
//! Environment knobs:
//! * `ADV_RESIDENT_MIB` sets the block the parent holds (default 128).
//! * `ADV_VM_ENTRIES` adds that many unmergeable regions (default 0).
//! * `ADV_NO_BG` makes every "background" spawn a plain foreground one.
//! * `ADV_CONTEND=n` runs the contention stress mode with `n` background threads.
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
//! * `bg spawn call`: the background spawn call itself.

mod common;

#[cfg(target_os = "macos")]
fn main() {
    use common::{Case, Report, Row, Sample};
    use std::collections::BTreeMap;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};
    use waylode_lib::procguard;

    let mut report = Report::new("adv_w4b_fork_aftermath");
    let rounds = report.opts.samples(7);
    let warmup = report.opts.warmup(2);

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
        let contend_rounds = report.opts.samples(400);
        let stop = std::sync::atomic::AtomicBool::new(false);
        let mut waits = Vec::with_capacity(contend_rounds);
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
            for _ in 0..contend_rounds {
                waits.push(spawn_timed(false));
                std::thread::sleep(Duration::from_millis(2));
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
        });
        let mut ns: Vec<u64> = waits
            .into_iter()
            .map(|d| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX))
            .collect();
        ns.sort_unstable();
        let bg_total = background_spawns.load(std::sync::atomic::Ordering::Relaxed);
        report.note(format!(
            "ADV_CONTEND={threads}, entries={entries}, resident_mib={mib}, bg_spawns={bg_total}"
        ));
        report.push(Row {
            name: format!("fg spawn beside {threads} bg threads"),
            time_gated: false,
            ns,
            counters: BTreeMap::from([("threads", threads as u64)]),
            metrics: BTreeMap::from([("background_spawns", bg_total as f64)]),
            metric_ranges: BTreeMap::new(),
        });
        report.finish();
        return;
    }

    let mut fg_after_fg = Vec::with_capacity(rounds);
    let mut fg_after_bg = Vec::with_capacity(rounds);
    let mut fg_after_bg_later = Vec::with_capacity(rounds);
    let mut bg = Vec::with_capacity(rounds);
    for round in 0..rounds + warmup {
        spawn_timed(false);
        let a = spawn_timed(false);
        let b_spawn = spawn_timed(true);
        let b = spawn_timed(false);
        spawn_timed(true);
        std::thread::sleep(Duration::from_millis(5));
        let c = spawn_timed(false);
        if round >= warmup {
            fg_after_fg.push(u64::try_from(a.as_nanos()).unwrap_or(u64::MAX));
            bg.push(u64::try_from(b_spawn.as_nanos()).unwrap_or(u64::MAX));
            fg_after_bg.push(u64::try_from(b.as_nanos()).unwrap_or(u64::MAX));
            fg_after_bg_later.push(u64::try_from(c.as_nanos()).unwrap_or(u64::MAX));
        }
    }

    let make_row = |name: &str, mut ns: Vec<u64>| {
        ns.sort_unstable();
        Row {
            name: name.to_string(),
            time_gated: false,
            ns,
            counters: BTreeMap::from([("reaped", 1), ("resident_mib", mib as u64)]),
            metrics: BTreeMap::new(),
            metric_ranges: BTreeMap::new(),
        }
    };

    report.note(format!(
        "foreground spawn call after a background fork, {rounds} interleaved rounds, {mib} MiB held, {entries} VM entries"
    ));
    report.extend(vec![
        make_row("fg after fg", fg_after_fg),
        make_row("fg after bg", fg_after_bg),
        make_row("fg after bg, 5 ms later", fg_after_bg_later),
        make_row("bg spawn call", bg),
    ]);
    let _ = Case::new;
    let _ = Sample::default;
    std::hint::black_box(&resident);
    report.finish();
}

#[cfg(not(target_os = "macos"))]
fn main() {
    println!("the background band exists on macOS only; nothing to measure here");
}
