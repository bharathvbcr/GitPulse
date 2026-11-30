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
//! `cargo test --release --lib -- --ignored --nocapture --test-threads=1 ack_cost`
//! The counters are the process's (the in-process host shares it), so a block's
//! numbers include both ends of the socket. The idle row is the background the
//! blocks are read against.
//!
//! Result (Apple silicon, release, 2000 acks per block, ABBA): an answered
//! ack costs about 10.5 us of CPU, 2 voluntary context switches and 4 unix
//! syscalls, p50 9.7 us wall; a one-way ack costs about 3.8 us of CPU, 0.2
//! switches and 2.7 syscalls. Those are the socket leg only (this test does not
//! price the Tauri invoke, the tokio await or the `control_async` pool hop in
//! `commands/terminals.rs`). Rates they were multiplied by, from the bound above:
//! - Frame-paced output (about 60 acks/s): 0.063% of a core answered, 0.023%
//!   one-way.
//! - The documented 58-60 MiB/s flood (`docs/PERFORMANCE.md`, 2026-10-28): about
//!   480 threshold flushes plus up to 60 frame flushes, about 540 acks/s, which
//!   is about 0.57% of a core answered (inferred from the 10.5 us above, not
//!   measured at that rate), 1.8x under the 1% that would justify changing the
//!   wire.
//!
//! Acknowledgements stay answered (a refused one is still reported to the view)
//! on the frame-paced figure. At flood rate the margin is thin and the full
//! invoke-to-host path is unpriced, so that case is undecided, not passed.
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

fn report(name: &str, n: usize, wall: Duration, spent: Counters, mut each: Vec<Duration>) {
    each.sort();
    let per = |v: i64| v as f64 / n as f64;
    eprintln!(
        "ACKCOST {name}: n={n} wall/ack={:?} p50={:?} p99={:?} cpu/ack={:?} \
         vcsw/ack={:.2} ivcsw/ack={:.2} unix_syscalls/ack={:.2} mach_syscalls/ack={:.2}",
        wall / n as u32,
        percentile(&each, 0.5),
        percentile(&each, 0.99),
        spent.cpu / n as u32,
        per(spent.voluntary_switches),
        per(spent.involuntary_switches),
        per(spent.unix_syscalls),
        per(spent.mach_syscalls),
    );
}

/// What one acknowledgement costs, answered and one-way, interleaved ABBA so a
/// drift in the host's load does not favour an arm.
#[test]
#[ignore = "a measurement: run in release mode with --ignored --nocapture"]
fn what_an_output_acknowledgement_costs() {
    const BLOCK: usize = 2000;
    const HELD: usize = 200_000;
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

    for (round, answered) in [true, false, false, true].into_iter().enumerate() {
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
        report(
            &format!(
                "{} (round {round})",
                if answered { "answered" } else { "one-way " }
            ),
            BLOCK,
            wall,
            since(before, counters()),
            each,
        );
    }
}
