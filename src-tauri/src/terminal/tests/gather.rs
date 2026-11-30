//! How the reader cuts a program's output into messages, measured on a real
//! PTY child that prints Claude-Code-like DEC 2026 frames
//! (`ESC[?2026h ESC[H <text> ESC[?2026l`).
use super::{init_test_repo, recording, wait_until};
use crate::procguard::LockedSpawn;
use crate::terminal::*;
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
    run_script(script, frames * FRAME_LEN)
}

/// Runs `script` (which must end in `exec cat`, so the session outlives its
/// output) until the view has been sent `total` bytes.
fn run_script(script: String, total: usize) -> Measured {
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let app = tauri::test::mock_builder().build(crate::context()).unwrap();
    let state = TerminalSessions::default();
    let (view, log) = recording();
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
    let seen = |log: &Arc<Mutex<Vec<Vec<u8>>>>| -> usize {
        log.lock().unwrap().iter().map(Vec::len).sum()
    };
    assert!(
        wait_until(Duration::from_secs(120), || seen(&log) >= total),
        "the view was sent {} of {total} bytes",
        seen(&log)
    );
    let stats = engine_session_telemetry(&state.test_engine, &spawned.id)
        .expect("the session is open")
        .output_messages;
    let _ = kill_session(&state, &spawned.id, KillOrigin::Unspecified);
    let messages = log.lock().unwrap().clone();

    // Message boundaries as offsets into the whole stream; a boundary inside
    // an open..close pair splits that block.
    let stream: Vec<u8> = messages.concat();
    let mut boundaries = Vec::new();
    let mut at = 0;
    for message in &messages {
        at += message.len();
        boundaries.push(at);
    }
    let (mut blocks, mut split_blocks) = (0, 0);
    let mut from = 0;
    while let Some(open) = find(&stream, OPEN, from) {
        let Some(close) = find(&stream, CLOSE, open) else {
            break;
        };
        let end = close + CLOSE.len();
        blocks += 1;
        if boundaries.iter().any(|b| *b > open && *b < end) {
            split_blocks += 1;
        }
        from = end;
    }
    Measured {
        messages,
        stats,
        split_blocks,
        blocks,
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

/// The defect: a renderer that pauses between its opener and the rest of its
/// frame (5 ms here, far inside the 50 ms bound, so a loaded host cannot
/// stretch it past the bound) had the opener sent alone, because a read under
/// `GATHER_MIN_BYTES` was sent at once. Every block was cut.
#[test]
fn a_frame_paused_between_its_opener_and_its_closer_is_sent_whole() {
    let frames = 20;
    let script = format!(
        "perl -e 'use Time::HiRes qw(sleep); $|=1; my $body = \"x\" x 80; \
         for (1..{frames}) {{ print \"\\e[?2026h\\e[H\"; sleep(0.005); \
         print $body . \"\\e[?2026l\"; sleep(0.02); }}'; exec cat"
    );
    let m = run_script(script, frames * FRAME_LEN);
    report("paused-5ms-inside-block", &m);
    assert_eq!(m.blocks, frames);
    assert_eq!(m.split_blocks, 0, "blocks cut across messages");
}

/// Guards the bound (this passes without the hold too): a block that is never
/// closed is sent once `SYNC_MAX_HOLD` has run out, and what the program prints
/// afterwards is not held for a closer it will never send.
#[test]
fn a_block_that_is_never_closed_is_sent_at_its_bound_and_later_output_is_not_held() {
    let script = "perl -e 'use Time::HiRes qw(sleep); $|=1; print \"\\e[?2026hstuck\"; \
                  sleep(0.3); print \"after\";'; exec cat"
        .to_string();
    let m = run_script(script, 8 + 5 + 5);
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
