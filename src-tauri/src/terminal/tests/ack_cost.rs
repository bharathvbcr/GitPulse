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
//! Run in release mode, alone:
//! `cargo test --release --lib -- --ignored --nocapture --test-threads=1 what_an_output_acknowledgement_costs`
//! (`ACKCOST_SETS=n` changes the 5 real ABBA sets; the test ends by closing its session.)
//! The counters are the process's (the in-process host shares it), so a block's
//! numbers include both ends of the socket. The idle row is the background the
//! blocks are read against.
//!
//! Result (Apple M5 Pro, 18 cpus, release, 2000 acks per block; ONE process run,
//! host load average 10.8 to 13 on 18 cpus throughout; raw output committed in
//! `docs/perf-data/ack-cost-2026-11-30.txt`). Two null sets (the answered ack in
//! both arms of an ABBA set) gave a gap between arms of 3.7% and 0.5% of CPU per
//! ack: that is the noise floor. Then 5 ABBA sets (answered, one-way, one-way,
//! answered), each reduced to one mean per arm; median (min to max) over the 5:
//! - answered: 11.1 us CPU per ack (10.4 to 11.4), 2.00 voluntary switches,
//!   4.00 unix syscalls, p50 10.0 us wall (9.9 to 10.1).
//! - one-way: 5.5 us CPU per ack (4.1 to 7.1, set means 4.09 to 7.05 that
//!   the 2 null sets cannot explain, so read it as "4 to 7"), 0.14 switches
//!   (0.09 to 0.18), 2.72 unix syscalls (2.66 to 2.72), p50 1.6 us (1.0 to 2.2).
//!
//! The earlier single ABBA set (10.5 us answered, 3.8 us one-way, p50 9.7 us)
//! sits inside or at the edge of these ranges. `load1` in each line is the
//! kernel's 1-minute average, which barely moves in a 100 s run: it is a label for
//! the run, not a per-block measurement. The counters are the socket leg only (this
//! test does not price the Tauri invoke, the tokio await or the `control_async`
//! pool hop in `commands/terminals.rs`). Rates they were multiplied by, from the
//! bound above, using the answered median of 11.1 us:
//! - Frame-paced output (about 60 acks/s): 0.067% of a core answered.
//! - The documented 58-60 MiB/s flood (`docs/PERFORMANCE.md`, 2026-10-28, a Chrome
//!   benchmark, NOT a WKWebView delivery rate): about 480 threshold flushes plus up
//!   to 60 frame flushes, about 540 acks/s, which is about 0.60% of a core
//!   answered (inferred from the 11.1 us above, not measured at that rate), 1.7x
//!   under the 1% that would justify changing the wire.
//!
//! The conclusion is unchanged: acknowledgements stay answered (a refused one is
//! still reported to the view) at frame-paced rate. At flood rate the margin is
//! thin, the rate itself is not a WKWebView figure and the full invoke-to-host
//! path is unpriced, so that case is undecided, not passed.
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
    let mut out = Counters {
        cpu: tv(usage.ru_utime) + tv(usage.ru_stime),
        voluntary_switches: usage.ru_nvcsw,
        involuntary_switches: usage.ru_nivcsw,
        ..Counters::default()
    };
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

/// Median, min and max of `values` (not empty).
fn spread(values: &mut [f64]) -> (f64, f64, f64) {
    values.sort_by(|a, b| a.total_cmp(b));
    let n = values.len();
    let median = if n % 2 == 1 {
        values[n / 2]
    } else {
        (values[n / 2 - 1] + values[n / 2]) / 2.0
    };
    (median, values[0], values[n - 1])
}

fn summarize(label: &str, sets: &[Block]) {
    for (metric, get) in [
        ("cpu_us/ack", (|b: &Block| b.cpu_us) as fn(&Block) -> f64),
        ("vcsw/ack", |b| b.vcsw),
        ("unix_syscalls/ack", |b| b.unix_syscalls),
        ("p50_us", |b| b.p50_us),
        ("load1", |b| b.load1),
    ] {
        let mut v: Vec<f64> = sets.iter().map(get).collect();
        let (median, min, max) = spread(&mut v);
        eprintln!(
            "ACKCOST summary {label} {metric}: n={} median={median:.2} min={min:.2} max={max:.2}",
            sets.len()
        );
    }
}

/// What one acknowledgement costs, answered and one-way. Each set is four
/// blocks interleaved ABBA so a drift in the host's load does not favour an arm.
/// The null sets run the same configuration (answered) in both arms: the gap
/// between their arms is the noise floor every real gap is read against. Then
/// `ACKCOST_SETS` (default 5) real sets, each giving one answered mean and one
/// one-way mean; the summary is the median and the min/max across sets.
#[test]
#[ignore = "a measurement: run in release mode with --ignored --nocapture"]
fn what_an_output_acknowledgement_costs() {
    const BLOCK: usize = 2000;
    const HELD: usize = 200_000;
    const NULL_SETS: usize = 2;
    let sets: usize = std::env::var("ACKCOST_SETS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(5);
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
    let script = format!("head -c {HELD} /dev/zero | tr '\\0' x; exec cat");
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
    assert!(wait_until(Duration::from_secs(10), || delivered
        .load(AtomicOrdering::Relaxed)
        >= HELD));

    let run = |name: &str, answered: bool| -> Block {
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
        report(name, BLOCK, wall, since(before, counters()), each)
    };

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

    // Same configuration in both arms: the noise floor.
    let mut null_gaps = Vec::new();
    for set in 0..NULL_SETS {
        let a1 = run(&format!("null A (set {set}, block 0)"), true);
        let b1 = run(&format!("null B (set {set}, block 1)"), true);
        let b2 = run(&format!("null B (set {set}, block 2)"), true);
        let a2 = run(&format!("null A (set {set}, block 3)"), true);
        let (a, b) = (mean(a1, a2), mean(b1, b2));
        eprintln!(
            "ACKCOST null set {set}: A cpu_us/ack={:.2} B={:.2} gap={:.1}%",
            a.cpu_us,
            b.cpu_us,
            (b.cpu_us - a.cpu_us).abs() / a.cpu_us * 100.0
        );
        null_gaps.push((b.cpu_us - a.cpu_us).abs() / a.cpu_us * 100.0);
    }
    let (median, min, max) = spread(&mut null_gaps);
    eprintln!(
        "ACKCOST summary null cpu gap (|B-A|/A, percent): n={NULL_SETS} median={median:.1} min={min:.1} max={max:.1}"
    );

    let mut answered = Vec::new();
    let mut one_way = Vec::new();
    for set in 0..sets {
        let a1 = run(&format!("answered (set {set}, block 0)"), true);
        let o1 = run(&format!("one-way  (set {set}, block 1)"), false);
        let o2 = run(&format!("one-way  (set {set}, block 2)"), false);
        let a2 = run(&format!("answered (set {set}, block 3)"), true);
        answered.push(mean(a1, a2));
        one_way.push(mean(o1, o2));
    }
    summarize("answered", &answered);
    summarize("one-way", &one_way);

    // The session would otherwise outlive the test, `cat` holding its pty.
    kill_session(&state, &spawned.id, KillOrigin::Unspecified).unwrap();
}
