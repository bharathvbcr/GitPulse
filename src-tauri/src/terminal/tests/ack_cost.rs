// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A measurement, not a test of behaviour: what an output acknowledgement costs
//! the app and the host, and how often a view sends one.
//!
//! The view coalesces credit (`createAckCoalescer`, `outputCredit.ts`): owed
//! credit is sent at the next animation frame, or at once when it reaches
//! `ACK_FLUSH_THRESHOLD` (`OUTPUT_CREDIT_WINDOW / 4` = 128 KiB). So the rate per
//! active pane is not capped at the frame rate; it is at most
//! `frame rate + throughput / 128 KiB`, about 8 acks/s per MB/s painted on top
//! of up to 60 frame flushes (more on a 120 Hz display; the WKWebView frame rate
//! was not measured). What is left to price is the round trip behind each: a
//! request on the host socket that waits for the host's answer, against the same
//! request sent without waiting (`ack_one_way`, test-only).
//!
//! Run in release mode, alone, with this exact filter (a looser one such as
//! `ack_cost` also matches the ignored watcher test
//! `measure_callback_cost_of_ignored_churn_main_versus_stage_1`, which ran for
//! about 100 s in the first committed output):
//! `cargo test --release --lib -- --ignored --nocapture --test-threads=1 what_an_output_acknowledgement_costs`
//! (`ACKCOST_SETS=n`, 1 to 40, changes the 5 real ABBA sets; `ACKCOST_GAP_MS`
//! is the pause before each set, 3000 by default; the test ends by closing its
//! session and checks it is gone.) The counters are the process's (the
//! in-process host shares it), so a block's numbers include both ends of the
//! socket. The idle row is the background the blocks are read against.
//!
//! Result (Apple M5 Pro, 18 cpus, release, 2000 acks per block; ONE process
//! run, 29.8 s, `1 passed`; raw output committed in
//! `docs/perf-data/ack-cost-2026-11-30.txt`). The host was busy: load1 15.97 at
//! the start, 13.52 at the end, 13.5 to 15.5 in the per-block labels (`load1` is
//! the kernel's 1-minute average, a label for the run, not a per-block reading).
//! One ABBA set takes about 0.1 s; sets are 3 s apart, so the 5 sets (and the
//! 4 null sets before them) are spread over about 25 s, not packed into one
//! moment. Null sets (the same configuration in both arms): answered gaps 2.2%
//! and 0.1% of CPU per ack, one-way gaps 3.4% and 3.0%, so the one-way arm is
//! noisier. Then 5 ABBA sets (answered, one-way, one-way, answered), each reduced
//! to one mean per arm; median (min to max) over the 5 set means:
//! - answered: 12.8 us CPU per ack (11.9 to 20.5; set 0, the first after the null
//!   sets, ran at 15.5 and 25.6 us per block and is the outlier, the other four
//!   sets are 11.9 to 13.4), 2.00 voluntary switches, 4.00 unix syscalls, p50
//!   10.4 us wall (10.3 to 22.8).
//! - one-way: 5.0 us CPU per ack (4.9 to 6.8), 0.09 switches (0.07 to 0.11),
//!   2.57 unix syscalls (2.32 to 2.68), p50 1.35 us (1.2 to 2.2). The ten blocks
//!   fall in two groups that follow time, not arm order: sets 0 to 2 are 4.4 to
//!   5.3 us, sets 3 and 4 are 6.1 to 7.1 us. Read it as "4.4 to 7.1", not a point.
//!
//! The first committed run (11.1 us answered, 5.5 us one-way, host load about 11)
//! used the wider filter above and packed all its blocks into 0.43 s; it is in
//! git history (893b1b377), not a replicate of this one; this run's answered figure is
//! 15% higher, at a higher host load. This is still one process run.
//! The counters are the socket leg only (this test does not price the Tauri
//! invoke, the tokio await or the `control_async` pool hop in
//! `commands/terminals.rs`). Rates they were multiplied by, using the answered
//! median of 12.8 us (inferred products, not measured at those rates):
//! - Frame-paced output (about 60 acks/s): 0.077% of a core answered.
//! - The documented 58-60 MiB/s flood (`docs/PERFORMANCE.md`, 2026-10-28, a Chrome
//!   benchmark, NOT a WKWebView delivery rate): about 480 threshold flushes plus up
//!   to 60 frame flushes, about 540 acks/s, which is about 0.69% of a core at the
//!   median, 1.45x under the 1% that would justify changing the wire, and 1.1% at
//!   the slowest set (20.5 us), over it.
//!
//! The conclusion holds for frame-paced output: acknowledgements stay answered (a
//! refused one is still reported to the view). At flood rate the margin is
//! thinner than the first run suggested (1.45x, not 1.7x, and one set crossed
//! 1%), the rate is not a WKWebView figure and the full invoke-to-host path is
//! unpriced, so that case is undecided, not passed.
use super::{init_test_repo, wait_until};
use crate::terminal::*;
use std::sync::atomic::{AtomicUsize, Ordering as AtomicOrdering};
use std::time::{Duration, Instant};

/// Process-wide counters: user+system CPU, context switches, and (macOS) the
/// kernel's own count of BSD and Mach syscalls.
#[derive(Clone, Copy, Default)]
struct Counters {
    cpu: Duration,
    voluntary_switches: i64,
    involuntary_switches: i64,
    unix_syscalls: i64,
    mach_syscalls: i64,
}

fn counters() -> Counters {
    let mut usage: libc::rusage = unsafe { std::mem::zeroed() };
    // SAFETY: `usage` is a valid, writable rusage.
    unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut usage) };
    let tv = |t: libc::timeval| Duration::new(t.tv_sec as u64, t.tv_usec as u32 * 1000);
    let out = Counters {
        cpu: tv(usage.ru_utime) + tv(usage.ru_stime),
        voluntary_switches: usage.ru_nvcsw,
        involuntary_switches: usage.ru_nivcsw,
        ..Counters::default()
    };
    // Only the macOS task counters below are added to it.
    #[cfg(target_os = "macos")]
    let mut out = out;
    #[cfg(target_os = "macos")]
    {
        // `task_events_info`: eight `integer_t`s, flavor 2.
        extern "C" {
            static mach_task_self_: u32;
            fn task_info(task: u32, flavor: u32, out: *mut i32, count: *mut u32) -> i32;
        }
        let mut info = [0i32; 8];
        let mut count = 8u32;
        // SAFETY: `info` holds `count` integers; the task is this process.
        let status = unsafe { task_info(mach_task_self_, 2, info.as_mut_ptr(), &mut count) };
        if status == 0 {
            out.mach_syscalls = i64::from(info[5]);
            out.unix_syscalls = i64::from(info[6]);
        }
    }
    out
}

fn since(a: Counters, b: Counters) -> Counters {
    Counters {
        cpu: b.cpu.saturating_sub(a.cpu),
        voluntary_switches: b.voluntary_switches - a.voluntary_switches,
        involuntary_switches: b.involuntary_switches - a.involuntary_switches,
        unix_syscalls: b.unix_syscalls - a.unix_syscalls,
        mach_syscalls: b.mach_syscalls - a.mach_syscalls,
    }
}

fn percentile(sorted: &[Duration], p: f64) -> Duration {
    sorted[((sorted.len() - 1) as f64 * p) as usize]
}

/// What one block of acknowledgements cost, per ack.
#[derive(Clone, Copy)]
struct Block {
    cpu_us: f64,
    vcsw: f64,
    unix_syscalls: f64,
    p50_us: f64,
    load1: f64,
}

fn load1() -> f64 {
    let mut load = [0f64; 1];
    // SAFETY: `load` has room for the one sample asked for.
    if unsafe { libc::getloadavg(load.as_mut_ptr(), 1) } == 1 {
        load[0]
    } else {
        f64::NAN
    }
}

fn report(name: &str, n: usize, wall: Duration, spent: Counters, mut each: Vec<Duration>) -> Block {
    each.sort();
    let per = |v: i64| v as f64 / n as f64;
    let block = Block {
        cpu_us: spent.cpu.as_secs_f64() * 1e6 / n as f64,
        vcsw: per(spent.voluntary_switches),
        unix_syscalls: per(spent.unix_syscalls),
        p50_us: percentile(&each, 0.5).as_secs_f64() * 1e6,
        load1: load1(),
    };
    eprintln!(
        "ACKCOST {name}: n={n} wall/ack={:?} p50={:?} p99={:?} cpu/ack={:?} \
         vcsw/ack={:.2} ivcsw/ack={:.2} unix_syscalls/ack={:.2} mach_syscalls/ack={:.2} load1={:.2}",
        wall / n as u32,
        percentile(&each, 0.5),
        percentile(&each, 0.99),
        spent.cpu / n as u32,
        block.vcsw,
        per(spent.involuntary_switches),
        block.unix_syscalls,
        per(spent.mach_syscalls),
        block.load1,
    );
    block
}

fn mean(a: Block, b: Block) -> Block {
    let m = |f: fn(&Block) -> f64| (f(&a) + f(&b)) / 2.0;
    Block {
        cpu_us: m(|x| x.cpu_us),
        vcsw: m(|x| x.vcsw),
        unix_syscalls: m(|x| x.unix_syscalls),
        p50_us: m(|x| x.p50_us),
        load1: m(|x| x.load1),
    }
}

/// Median, min and max of `values`; `None` when there is nothing to summarize.
fn spread(values: &mut [f64]) -> Option<(f64, f64, f64)> {
    if values.is_empty() {
        return None;
    }
    values.sort_by(|a, b| a.total_cmp(b));
    let n = values.len();
    let median = if n % 2 == 1 {
        values[n / 2]
    } else {
        (values[n / 2 - 1] + values[n / 2]) / 2.0
    };
    Some((median, values[0], values[n - 1]))
}

fn summarize(label: &str, unit: &str, sets: &[Block]) {
    for (metric, get) in [
        ("cpu_us/ack", (|b: &Block| b.cpu_us) as fn(&Block) -> f64),
        ("vcsw/ack", |b| b.vcsw),
        ("unix_syscalls/ack", |b| b.unix_syscalls),
        ("p50_us", |b| b.p50_us),
        ("load1", |b| b.load1),
    ] {
        let mut v: Vec<f64> = sets.iter().map(get).collect();
        match spread(&mut v) {
            Some((median, min, max)) => eprintln!(
                "ACKCOST summary {label} {metric}: {unit} n={} median={median:.2} min={min:.2} max={max:.2}",
                sets.len()
            ),
            None => eprintln!("ACKCOST summary {label} {metric}: {unit} n=0 (nothing measured)"),
        }
    }
}

/// Real ABBA sets asked for: 1 to `MAX_SETS`. Anything else is refused, not
/// replaced by the default, so a typo cannot be mistaken for a measurement.
const MAX_SETS: usize = 40;
const DEFAULT_SETS: usize = 5;
const BLOCK: usize = 2000;
const NULL_SETS: usize = 2;

fn parse_sets(raw: Option<&str>) -> Result<usize, String> {
    let Some(raw) = raw else {
        return Ok(DEFAULT_SETS);
    };
    match raw.trim().parse::<usize>() {
        Ok(n) if (1..=MAX_SETS).contains(&n) => Ok(n),
        _ => Err(format!(
            "ACKCOST_SETS={raw:?} is not a whole number from 1 to {MAX_SETS}"
        )),
    }
}

/// Bytes of credit the session must hold: one byte is repaid per ack, a block
/// is `BLOCK` acks plus the trailing answered one, and there are 4 blocks per
/// set (2 null answered sets, 2 null one-way sets, `sets` real ones).
fn credit_needed(sets: usize) -> usize {
    (4 * (2 * NULL_SETS + sets)) * (BLOCK + 1) + CREDIT_SLACK
}

/// Credit held beyond the acks the run sends.
const CREDIT_SLACK: usize = 1000;

/// Closes the measured session even when an assertion fails first.
struct EndSession<'a> {
    state: &'a TerminalSessions,
    id: String,
}

impl Drop for EndSession<'_> {
    fn drop(&mut self) {
        let _ = kill_session(self.state, &self.id, KillOrigin::Unspecified);
    }
}

/// What one acknowledgement costs, answered and one-way. Each set is four
/// blocks interleaved ABBA so a drift in the host's load does not favour an arm.
/// Null sets run the same configuration in both arms (answered, then one-way):
/// the gap between their arms is the noise floor each real gap is read against.
/// Then `ACKCOST_SETS` (default 5) real sets, each giving one answered mean and
/// one one-way mean, separated by `ACKCOST_GAP_MS` (default 3000) so the run
/// spans tens of seconds of host load, not a fraction of one. The summary is the
/// median and min/max across sets and, separately, across every block.
#[test]
#[ignore = "a measurement: run in release mode with --ignored --nocapture"]
fn what_an_output_acknowledgement_costs() {
    let sets = parse_sets(std::env::var("ACKCOST_SETS").ok().as_deref()).unwrap();
    let gap = Duration::from_millis(
        std::env::var("ACKCOST_GAP_MS")
            .ok()
            .map(|v| v.parse().expect("ACKCOST_GAP_MS is milliseconds"))
            .unwrap_or(3000),
    );
    let held = credit_needed(sets);
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    let state = TerminalSessions::default();
    let delivered = Arc::new(AtomicUsize::new(0));
    let into = delivered.clone();
    let view = OutputSink::channel(tauri::ipc::Channel::new(move |body| {
        if let tauri::ipc::InvokeResponseBody::Raw(bytes) = body {
            into.fetch_add(bytes.len(), AtomicOrdering::Relaxed);
        }
        Ok(())
    }));
    // Output nobody acknowledges: credit to repay one byte at a time.
    let script = format!("head -c {held} /dev/zero | tr '\\0' x; exec cat");
    let spawned = spawn_session_inner(
        app.handle(),
        &state,
        dir.path().to_str().unwrap(),
        None,
        24,
        80,
        Some("/bin/sh".into()),
        Some(vec!["-c".into(), script]),
        None,
        view,
        None,
    )
    .unwrap();
    let _end = EndSession {
        state: &state,
        id: spawned.id.clone(),
    };
    assert!(wait_until(Duration::from_secs(10), || delivered
        .load(AtomicOrdering::Relaxed)
        >= held));

    let origin = Instant::now();
    // Every ack the run sends, counted where it is sent: the credit held is
    // checked against this, not against a second copy of the loop's shape.
    let sent = std::cell::Cell::new(0usize);
    let run = |name: &str, answered: bool| -> Block {
        sent.set(sent.get() + BLOCK + 1);
        let mut each = Vec::with_capacity(BLOCK);
        let before = counters();
        let started = Instant::now();
        for _ in 0..BLOCK {
            let one = Instant::now();
            if answered {
                state.host.ack(&spawned.id, 1).unwrap();
            } else {
                state.host.ack_one_way(&spawned.id, 1).unwrap();
            }
            each.push(one.elapsed());
        }
        // The host handles a connection's frames in order: this answered ack
        // returns only after every one-way ack before it was applied.
        state.host.ack(&spawned.id, 1).unwrap();
        let wall = started.elapsed();
        eprintln!("ACKCOST at t={:.1}s:", origin.elapsed().as_secs_f64());
        report(name, BLOCK, wall, since(before, counters()), each)
    };

    eprintln!(
        "\nACKCOST start: load1={:.2} sets={sets} gap={gap:?}",
        load1()
    );
    let before = counters();
    let started = Instant::now();
    std::thread::park_timeout(Duration::from_secs(2));
    report(
        "idle (per 2 s, divided by n=1)",
        1,
        started.elapsed(),
        since(before, counters()),
        vec![Duration::ZERO],
    );

    // Same configuration in both arms: the noise floor, for each arm kind.
    for (kind, answered) in [("answered", true), ("one-way", false)] {
        let mut gaps = Vec::new();
        for set in 0..NULL_SETS {
            std::thread::sleep(gap);
            let a1 = run(&format!("null {kind} A (set {set}, block 0)"), answered);
            let b1 = run(&format!("null {kind} B (set {set}, block 1)"), answered);
            let b2 = run(&format!("null {kind} B (set {set}, block 2)"), answered);
            let a2 = run(&format!("null {kind} A (set {set}, block 3)"), answered);
            let (a, b) = (mean(a1, a2), mean(b1, b2));
            let pct = (b.cpu_us - a.cpu_us).abs() / a.cpu_us * 100.0;
            eprintln!(
                "ACKCOST null {kind} set {set}: A cpu_us/ack={:.2} B={:.2} gap={pct:.1}%",
                a.cpu_us, b.cpu_us
            );
            gaps.push(pct);
        }
        let (median, min, max) = spread(&mut gaps).expect("NULL_SETS is not zero");
        eprintln!(
            "ACKCOST summary null {kind} cpu gap (|B-A|/A, percent): n={NULL_SETS} median={median:.1} min={min:.1} max={max:.1}"
        );
    }

    let (mut answered, mut one_way) = (Vec::new(), Vec::new());
    let (mut answered_blocks, mut one_way_blocks) = (Vec::new(), Vec::new());
    for set in 0..sets {
        std::thread::sleep(gap);
        let a1 = run(&format!("answered (set {set}, block 0)"), true);
        let o1 = run(&format!("one-way  (set {set}, block 1)"), false);
        let o2 = run(&format!("one-way  (set {set}, block 2)"), false);
        let a2 = run(&format!("answered (set {set}, block 3)"), true);
        answered.push(mean(a1, a2));
        one_way.push(mean(o1, o2));
        answered_blocks.extend([a1, a2]);
        one_way_blocks.extend([o1, o2]);
    }
    summarize("answered", "per-set means", &answered);
    summarize("one-way", "per-set means", &one_way);
    summarize("answered", "per-block", &answered_blocks);
    summarize("one-way", "per-block", &one_way_blocks);
    let mut modes: Vec<f64> = one_way_blocks.iter().map(|b| b.cpu_us).collect();
    modes.sort_by(|a, b| a.total_cmp(b));
    eprintln!("ACKCOST one-way blocks cpu_us/ack sorted: {modes:.2?}");
    eprintln!(
        "ACKCOST end: load1={:.2} elapsed={:.1}s",
        load1(),
        origin.elapsed().as_secs_f64()
    );

    assert_eq!(
        sent.get() + CREDIT_SLACK,
        held,
        "credit_needed no longer matches the blocks this run sends"
    );

    // The session must not outlive the test, `cat` holding its pty.
    kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
    assert!(
        wait_until(Duration::from_secs(5), || list_sessions(&state)
            .map(|all| all.iter().all(|s| s.id != spawned.id))
            .unwrap_or(false)),
        "the measured session is still listed after kill_session"
    );
}

#[test]
fn summarizing_nothing_says_so_and_does_not_panic() {
    assert_eq!(spread(&mut []), None);
    assert_eq!(spread(&mut [3.0, 1.0, 2.0]), Some((2.0, 1.0, 3.0)));
    assert_eq!(spread(&mut [4.0, 1.0]), Some((2.5, 1.0, 4.0)));
    summarize("none", "per-set means", &[]);
}

#[test]
fn the_set_count_is_refused_when_it_is_not_a_usable_number() {
    assert_eq!(parse_sets(None), Ok(DEFAULT_SETS));
    assert_eq!(parse_sets(Some("12")), Ok(12));
    for bad in ["0", "ten", "", "-1", "41", "1.5"] {
        assert!(parse_sets(Some(bad)).is_err(), "{bad:?} must be refused");
    }
}

#[test]
fn the_credit_held_covers_every_ack_the_run_sends() {
    for sets in [1, DEFAULT_SETS, MAX_SETS] {
        let blocks = 4 * (2 * NULL_SETS + sets);
        assert!(credit_needed(sets) >= blocks * (BLOCK + 1), "sets={sets}");
    }
    // 200 KB held, as before the knob was derived, ran out at 21 sets (the
    // first layout, with one answered ack per block fewer, ran out at 23).
    assert!(credit_needed(20) <= 200_000);
    assert!(credit_needed(21) > 200_000);
}
