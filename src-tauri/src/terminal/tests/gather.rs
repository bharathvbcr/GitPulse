// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How the reader cuts a program's output into messages, measured on a real
//! PTY child that prints Claude-Code-like DEC 2026 frames
//! (`ESC[?2026h ESC[H <text> ESC[?2026l`).
use super::{init_test_repo, wait_until};
use crate::alerts::bridge::order_stamp_ns;
use crate::procguard::LockedSpawn;
use crate::terminal::sync_scan::SYNC_MAX_HOLD;
use crate::terminal::*;
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// One frame: open (8) + home (3) + 80 text bytes + close (8).
const FRAME_LEN: usize = 99;
const OPEN: &[u8] = b"\x1b[?2026h";
const CLOSE: &[u8] = b"\x1b[?2026l";

/// What one run of `frames` frames looked like from the view's side.
struct Measured {
    messages: Vec<Vec<u8>>,
    stats: OutputMessageStats,
    /// Frames whose open and close landed in different messages.
    split_blocks: usize,
    /// Frames the stream held, whole.
    blocks: usize,
    /// Each block, in the order the stream held them.
    seen: Vec<SeenBlock>,
}

/// One DEC 2026 block as the view received it.
struct SeenBlock {
    /// Where the first message boundary inside it fell, in bytes from its
    /// opener; `None` when it arrived in one message.
    cut_at: Option<usize>,
    /// When the message carrying its opener reached the view, on the
    /// `CLOCK_MONOTONIC` clock `order_stamp_ns` reads.
    opener_arrived_ns: u64,
}

/// The view's messages, each with the instant it arrived (`order_stamp_ns`).
type Received = Arc<Mutex<Vec<(Vec<u8>, u64)>>>;

/// A sink that keeps each message raw, in order, with when it arrived. The
/// stamp is read as the message is handed over, so it is never earlier than
/// the reader's send.
fn timed_recording() -> (OutputSink, Received) {
    let log: Received = Arc::default();
    let into = log.clone();
    let sink = OutputSink::channel(tauri::ipc::Channel::new(move |body| {
        if let tauri::ipc::InvokeResponseBody::Raw(bytes) = body {
            let at = order_stamp_ns();
            into.lock().unwrap().push((bytes, at));
        }
        Ok(())
    }));
    (sink, log)
}

/// Spawns a child printing `frames` frames, `hz` per second (0: as fast as it
/// can), and returns what the view was sent and what the session counted.
fn run(frames: usize, hz: u32, writes: usize) -> Measured {
    let pace = if hz == 0 {
        String::new()
    } else {
        format!("$t += 1/{hz}; my $d = $t - time(); sleep($d) if $d > 0;")
    };
    // One write per frame, or the frame cut into open / body / close and
    // written back to back (a renderer that flushes between its parts).
    let print = if writes == 1 {
        "print \"\\e[?2026h\\e[H\" . $body . \"\\e[?2026l\";"
    } else {
        "print \"\\e[?2026h\\e[H\"; print $body; print \"\\e[?2026l\";"
    };
    let script = format!(
        "perl -e 'use Time::HiRes qw(sleep time); $|=1; my $t = time(); \
         my $body = \"x\" x 80; \
         for (1..{frames}) {{ {print} {pace} }}'; exec cat"
    );
    run_script(script, frames * FRAME_LEN, None)
}

/// Runs `script` (which must end in `exec cat`, so the session outlives its
/// output) with `env` added, until the view has been sent `total` bytes.
fn run_script(script: String, total: usize, env: Option<HashMap<String, String>>) -> Measured {
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    let state = TerminalSessions::default();
    let (view, log) = timed_recording();
    let spawned = spawn_session_inner(
        app.handle(),
        &state,
        dir.path().to_str().unwrap(),
        None,
        24,
        80,
        Some("/bin/sh".into()),
        Some(vec!["-c".into(), script]),
        env,
        view,
        None,
    )
    .unwrap();
    let seen = |log: &Received| -> usize { log.lock().unwrap().iter().map(|(m, _)| m.len()).sum() };
    assert!(
        wait_until(Duration::from_secs(120), || seen(&log) >= total),
        "the view was sent {} of {total} bytes",
        seen(&log)
    );
    let stats = engine_session_telemetry(&state.test_engine, &spawned.id)
        .expect("the session is open")
        .output_messages;
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    let (messages, arrivals): (Vec<Vec<u8>>, Vec<u64>) =
        log.lock().unwrap().iter().cloned().unzip();

    // Message boundaries as offsets into the whole stream; a boundary inside
    // an open..close pair splits that block.
    let stream: Vec<u8> = messages.concat();
    let mut boundaries = Vec::new();
    let mut at = 0;
    for message in &messages {
        at += message.len();
        boundaries.push(at);
    }
    let mut seen = Vec::new();
    let mut from = 0;
    while let Some(open) = find(&stream, OPEN, from) {
        let Some(close) = find(&stream, CLOSE, open) else {
            break;
        };
        let end = close + CLOSE.len();
        // The message holding the opener is the first to end past it.
        let carrier = boundaries.partition_point(|b| *b <= open);
        seen.push(SeenBlock {
            cut_at: boundaries
                .iter()
                .find(|b| **b > open && **b < end)
                .map(|b| b - open),
            opener_arrived_ns: arrivals[carrier],
        });
        from = end;
    }
    Measured {
        messages,
        stats,
        split_blocks: seen.iter().filter(|b| b.cut_at.is_some()).count(),
        blocks: seen.len(),
        seen,
    }
}

fn find(haystack: &[u8], needle: &[u8], from: usize) -> Option<usize> {
    haystack[from..]
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| i + from)
}

fn report(label: &str, m: &Measured) {
    let sizes: Vec<usize> = m.messages.iter().map(Vec::len).collect();
    let max = sizes.iter().max().copied().unwrap_or(0);
    let mut sorted = sizes.clone();
    sorted.sort_unstable();
    let p50 = sorted.get(sorted.len() / 2).copied().unwrap_or(0);
    println!(
        "[{label}] frames/blocks={} messages={} bytes={} buckets(<512,<1024,<4096,<16384,<=65536)={:?} \
         p50={p50}B max={max}B split_blocks={} ({:.1}%) host_load={}",
        m.blocks,
        m.stats.messages,
        m.stats.bytes,
        m.stats.buckets,
        m.split_blocks,
        100.0 * m.split_blocks as f64 / m.blocks.max(1) as f64,
        load(),
    );
}

fn load() -> String {
    std::process::Command::new("uptime")
        .output_locked()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .unwrap_or_default()
}

/// The session's own count is the view's count: every byte sent is counted
/// once, in the bucket its message's size names, and the snapshot is in the
/// telemetry the host serves (and so on the wire) without a protocol change.
#[test]
fn the_reader_counts_what_it_sends_by_message_size() {
    let m = run(200, 0, 1);
    report("burst-200", &m);
    let sent: Vec<usize> = m.messages.iter().map(Vec::len).collect();
    assert_eq!(m.stats.messages as usize, sent.len());
    assert_eq!(m.stats.bytes as usize, sent.iter().sum::<usize>());
    assert_eq!(m.stats.buckets.iter().sum::<u64>(), m.stats.messages);
    let mut expected = [0u64; 5];
    for len in sent {
        let bucket = MESSAGE_SIZE_BOUNDS
            .iter()
            .position(|bound| len < *bound)
            .unwrap_or(4);
        expected[bucket] += 1;
    }
    assert_eq!(m.stats.buckets, expected);
}

/// The bucket edges: below 512, below 1024, below 4096, below 16384, and
/// everything up to the chunk size in the last.
#[test]
fn message_size_buckets_split_at_their_documented_edges() {
    let counters = OutputMessageCounters::default();
    for len in [1, 511, 512, 1023, 1024, 4095, 4096, 16383, 16384, 65536] {
        counters.record(len);
    }
    let stats = counters.snapshot();
    assert_eq!(stats.buckets, [2, 2, 2, 2, 2]);
    assert_eq!(stats.messages, 10);
    assert_eq!(
        stats.bytes,
        1 + 511 + 512 + 1023 + 1024 + 4095 + 4096 + 16383 + 16384 + 65536
    );
}

/// Old telemetry payloads (no counts) still parse, and a session that has sent
/// nothing adds nothing to the wire form.
#[test]
fn message_stats_do_not_change_the_wire_form_until_something_is_sent() {
    let empty = serde_json::to_value(SessionTelemetry::default()).unwrap();
    assert!(empty.get("output_messages").is_none(), "{empty}");
    let mut busy = SessionTelemetry::default();
    busy.output_messages.messages = 1;
    let busy = serde_json::to_value(&busy).unwrap();
    assert_eq!(busy["output_messages"]["messages"], 1);
    let parsed: SessionTelemetry = serde_json::from_value(empty).unwrap();
    assert_eq!(parsed, SessionTelemetry::default());
}

/// What one paused frame came to, from both ends: the child's own record of
/// when it wrote, and the view's of when the message carrying the opener came.
#[derive(Clone, Copy, Debug)]
struct PausedFrame {
    /// A message boundary fell inside the block.
    split: bool,
    /// From just before the child wrote the opener to the arrival of the
    /// message that carried it.
    opener_lag: Duration,
    /// From just before the child wrote the opener to just after it wrote the
    /// closer: the pause as the child lived it, host load included.
    pause: Duration,
    /// Where the first boundary inside the block fell, from its opener.
    cut_at: Option<usize>,
}

/// What the reader did with a run of paused frames.
#[derive(Debug, Default, PartialEq, Eq)]
struct Verdict {
    /// Sent in one message: held until the closer came.
    whole: usize,
    /// Split, but only after the opener had waited out `SYNC_MAX_HOLD`: the
    /// bound did its job (the child, or the reader, was stalled past it).
    ran_out: usize,
    /// Split while the bound still had time left: the defect.
    cut: usize,
}

/// The reader stamps an opener when it reads it, which is after the child
/// wrote it, and sends it alone only once `SYNC_MAX_HOLD` has passed on that
/// stamp. So a split whose opener reached the view sooner than the bound after
/// the child wrote it was not waited for. The reader's `Instant` and the
/// `CLOCK_MONOTONIC` both ends of this measurement read may run at rates
/// apart by a slew (microseconds over 50 ms): this much is allowed for it.
const CLOCK_SLACK: Duration = Duration::from_millis(1);

fn judge(frames: &[PausedFrame]) -> Verdict {
    let mut verdict = Verdict::default();
    for frame in frames {
        if !frame.split {
            verdict.whole += 1;
        } else if frame.opener_lag + CLOCK_SLACK >= SYNC_MAX_HOLD {
            verdict.ran_out += 1;
        } else {
            verdict.cut += 1;
        }
    }
    verdict
}

/// Frames per round of the paused test.
const PAUSED_FRAMES: usize = 20;
/// Blocks that must have arrived whole before the test may pass: a host so
/// stalled that every bound ran out has checked nothing.
const MIN_WHOLE: usize = 15;
/// Rounds the test may run to reach `MIN_WHOLE`.
const MAX_ROUNDS: usize = 3;

/// Spawns a child printing `frames` frames, each with `pause` between its
/// opener and the rest, and records when it wrote each opener and closer.
fn run_paused(frames: usize, pause: Duration) -> (Measured, Vec<PausedFrame>) {
    let stamps_dir = tempfile::tempdir().unwrap();
    let stamps = stamps_dir.path().join("stamps");
    // Stamps are taken before the opener is written and after the closer is,
    // so the lag and the pause are never shorter than what really happened.
    // They are written once, renamed into place, so a file that exists is
    // whole, and then one more byte is printed: the session is killed once
    // the view has every byte, which is then after the file is in place. The
    // path comes in the environment, out of the quoting's way.
    let script = format!(
        "perl -e 'use Time::HiRes qw(sleep clock_gettime CLOCK_MONOTONIC); $|=1; \
         my $body = \"x\" x 80; my @s; \
         for (1..{frames}) {{ my $o = clock_gettime(CLOCK_MONOTONIC); \
         print \"\\e[?2026h\\e[H\"; sleep({pause}); print $body . \"\\e[?2026l\"; \
         push @s, sprintf(\"%.0f %.0f\", $o * 1e9, clock_gettime(CLOCK_MONOTONIC) * 1e9); \
         sleep(0.02); }} \
         my $p = $ENV{{GATHER_STAMPS}}; open(my $f, \">\", \"$p.part\") or die; \
         print $f join(\"\\n\", @s), \"\\n\"; close($f) or die; rename(\"$p.part\", $p) or die; print \".\";'; \
         exec cat",
        pause = pause.as_secs_f64(),
    );
    let env = HashMap::from([(
        "GATHER_STAMPS".to_string(),
        stamps.to_string_lossy().into_owned(),
    )]);
    let m = run_script(script, frames * FRAME_LEN + 1, Some(env));
    assert!(
        wait_until(Duration::from_secs(30), || stamps.exists()),
        "the child never wrote its stamps"
    );
    let written: Vec<(u64, u64)> = std::fs::read_to_string(&stamps)
        .unwrap()
        .lines()
        .map(|line| {
            let (open, close) = line.split_once(' ').expect("two stamps a line");
            (open.parse().unwrap(), close.parse().unwrap())
        })
        .collect();
    assert_eq!(m.blocks, frames, "blocks in the stream");
    assert_eq!(written.len(), frames, "frames the child stamped");
    let paused = m
        .seen
        .iter()
        .zip(&written)
        .map(|(block, &(open, close))| PausedFrame {
            split: block.cut_at.is_some(),
            opener_lag: Duration::from_nanos(block.opener_arrived_ns.saturating_sub(open)),
            pause: Duration::from_nanos(close.saturating_sub(open)),
            cut_at: block.cut_at,
        })
        .collect();
    (m, paused)
}

/// The defect: a renderer that pauses between its opener and the rest of its
/// frame had the opener sent alone, because a read under `GATHER_MIN_BYTES`
/// was sent at once. Every block was cut.
///
/// A pause is a wall-clock wait in another process, and a loaded host can
/// stretch it (or stall the reader) past `SYNC_MAX_HOLD`, when sending the
/// opener is what the bound is for: CI run 47514319903 (a 3-core macOS runner
/// at load 9.6) split one block of twenty that way. No margin on the pause
/// survives that, so the test does not lean on one: each split is judged by
/// when its opener really reached the view, and only a split made before the
/// bound ran out fails. Enough blocks must arrive whole for that to have been
/// checked at all; a host that stalls past the bound too often gets more
/// rounds, then fails as unjudged, never as a pass.
#[test]
fn a_frame_paused_between_its_opener_and_its_closer_is_sent_whole() {
    let mut total = Verdict::default();
    for round in 1..=MAX_ROUNDS {
        let (m, frames) = run_paused(PAUSED_FRAMES, Duration::from_millis(5));
        let verdict = judge(&frames);
        report(&format!("paused-5ms-inside-block round {round}"), &m);
        for (i, frame) in frames.iter().enumerate().filter(|(_, f)| f.split) {
            println!(
                "  block {i} split {:?} bytes in: the child paused {:?}, its opener reached the view {:?} after it was written",
                frame.cut_at, frame.pause, frame.opener_lag
            );
        }
        println!("  {verdict:?}");
        assert_eq!(
            verdict.cut, 0,
            "a block was cut before its bound ran out: {frames:?}"
        );
        total.whole += verdict.whole;
        total.ran_out += verdict.ran_out;
        if total.whole >= MIN_WHOLE {
            return;
        }
    }
    panic!(
        "not judged: only {} blocks arrived whole in {MAX_ROUNDS} rounds (at least {MIN_WHOLE} \
         needed); {} ran out their bound on a stalled host",
        total.whole, total.ran_out
    );
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

/// The flake itself (CI run 47514319903): one block of twenty was split after
/// the reader had held it for its whole bound. The old assertion counted every
/// split and failed the run; a block held that long and then sent is the bound
/// working, and only a split made inside the bound is the defect.
#[test]
fn a_block_split_only_after_its_bound_ran_out_is_not_a_cut() {
    let whole = PausedFrame {
        split: false,
        opener_lag: ms(6),
        pause: ms(5),
        cut_at: None,
    };
    let ran_out = PausedFrame {
        split: true,
        opener_lag: SYNC_MAX_HOLD + ms(12),
        pause: ms(70),
        cut_at: Some(11),
    };
    let mut frames = vec![whole; PAUSED_FRAMES - 1];
    frames.push(ran_out);
    assert_eq!(
        frames.iter().filter(|f| f.split).count(),
        1,
        "the run the old assertion (no split at all) failed"
    );
    assert_eq!(
        judge(&frames),
        Verdict {
            whole: PAUSED_FRAMES - 1,
            ran_out: 1,
            cut: 0
        }
    );
    // A stalled reader is the same: the child paused 5 ms, but the opener
    // went out only once the bound had passed.
    let reader_stalled = PausedFrame {
        pause: ms(5),
        ..ran_out
    };
    assert_eq!(judge(&[reader_stalled]).ran_out, 1);
}

/// A split the reader made with time left on the bound is a cut whatever the
/// child's pause was, and the edge is the bound less the clock slack.
#[test]
fn a_block_split_inside_its_bound_is_a_cut() {
    let cut = PausedFrame {
        split: true,
        opener_lag: ms(2),
        pause: ms(5),
        cut_at: Some(11),
    };
    assert_eq!(judge(&[cut]).cut, 1);
    let long_pause = PausedFrame {
        pause: ms(500),
        ..cut
    };
    assert_eq!(judge(&[long_pause]).cut, 1, "the pause does not excuse it");
    let at_edge = PausedFrame {
        opener_lag: SYNC_MAX_HOLD - CLOCK_SLACK,
        ..cut
    };
    assert_eq!(judge(&[at_edge]).ran_out, 1);
    let inside = PausedFrame {
        opener_lag: SYNC_MAX_HOLD - CLOCK_SLACK - Duration::from_micros(1),
        ..cut
    };
    assert_eq!(judge(&[inside]).cut, 1);
}

/// A round in which every bound ran out judged nothing: it does not count
/// toward a pass.
#[test]
fn a_round_where_every_bound_ran_out_judges_nothing() {
    let ran_out = PausedFrame {
        split: true,
        opener_lag: ms(80),
        pause: ms(80),
        cut_at: Some(11),
    };
    let verdict = judge(&[ran_out; PAUSED_FRAMES]);
    assert_eq!(verdict.cut, 0);
    assert!(verdict.whole < MIN_WHOLE);
}

/// Guards the bound (this passes without the hold too): a block that is never
/// closed is sent once `SYNC_MAX_HOLD` has run out, and what the program prints
/// afterwards is not held for a closer it will never send.
#[test]
fn a_block_that_is_never_closed_is_sent_at_its_bound_and_later_output_is_not_held() {
    let script = "perl -e 'use Time::HiRes qw(sleep); $|=1; print \"\\e[?2026hstuck\"; \
                  sleep(0.3); print \"after\";'; exec cat"
        .to_string();
    let m = run_script(script, 8 + 5 + 5, None);
    assert_eq!(
        m.messages,
        vec![b"\x1b[?2026hstuck".to_vec(), b"after".to_vec()]
    );
}

/// The measurement the stage plan asks for: 2000 frames at 60 Hz, then 2000
/// with no delay. Prints the distribution; run with
/// `cargo test --lib gather::measure -- --ignored --nocapture`.
#[test]
#[ignore = "measurement: 33 s of wall time"]
fn measure_2026_frame_messages() {
    let started = Instant::now();
    let paced = run(2000, 60, 1);
    report("paced-60Hz-2000", &paced);
    let burst = run(2000, 0, 1);
    report("burst-2000", &burst);
    let cut = run(2000, 60, 3);
    report("paced-60Hz-2000-three-writes-per-frame", &cut);
    let cut_burst = run(2000, 0, 3);
    report("burst-2000-three-writes-per-frame", &cut_burst);
    println!("measured in {:?}", started.elapsed());
}
