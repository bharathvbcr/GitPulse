//! A session ends when its process does, or when someone closes it — never
//! because the view showing it fell behind or went away.
//!
//! The defect these pin: the reader killed the agent when its view did not
//! acknowledge 256 KiB of output within the stall timeout (a hidden or
//! minimized window the OS throttles, a busy page), and a tab that unmounted
//! for any reason other than Close took its process with it.
//!
//! Real shells and real PTYs through the production functions; MockRuntime
//! supplies only the event sink.
#![cfg(unix)]
use base64::engine::general_purpose::STANDARD;
use base64::Engine;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{mpsc, Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::Listener;
use waylode_lib::procguard::LockedSpawn;
use waylode_lib::terminal::{
    acknowledge_output, attach_session, detach_session, kill_session, list_sessions,
    session_transcript, spawn_session, KillOrigin, OutputSink, TerminalSessions, TranscriptRead,
    RING_BYTES,
};

mod common;

// Floods write 4 MiB+ through the shared ptyd host; serialize tests within this
// integration binary so `--test-threads=8` does not contend on one PTY daemon.
static SERIAL: Mutex<()> = Mutex::new(());
fn serial() -> std::sync::MutexGuard<'static, ()> {
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

struct TerminalCleanup(TerminalSessions);
impl Drop for TerminalCleanup {
    fn drop(&mut self) {
        if let Err(error) = waylode_lib::terminal::shutdown_sessions(&self.0) {
            eprintln!("PTY test cleanup incomplete: {error}");
        }
    }
}

fn repo() -> tempfile::TempDir {
    waylode_lib::engine::process::run_process_with_unlimited_spawn_rate();
    let dir = tempfile::tempdir().unwrap();
    assert!(std::process::Command::new("git")
        .args(["init", "-q"])
        .arg(dir.path())
        .status_locked()
        .unwrap()
        .success());
    common::trust_repo(dir.path());
    dir
}

/// A view that can stop acknowledging, as a throttled window does, and
/// later catch up by repaying everything it was sent.
struct View {
    app: tauri::App<tauri::test::MockRuntime>,
    state: TerminalSessions,
    /// While false, chunks are received but not acknowledged.
    acking: Arc<AtomicBool>,
    /// Bytes received and not yet acknowledged, per session.
    owed: Arc<Mutex<Vec<(String, usize)>>>,
    received: Arc<AtomicUsize>,
    /// Acknowledgements refused as stale (only ever after a detach).
    stale: Arc<AtomicUsize>,
    record: Arc<AtomicBool>,
    recorded: Arc<Mutex<Vec<u8>>>,
    losses: Arc<Mutex<Vec<serde_json::Value>>>,
    exits: mpsc::Receiver<serde_json::Value>,
}

impl View {
    fn new(stall: Duration) -> Self {
        let app = tauri::test::mock_builder()
            .build(waylode_lib::context())
            .unwrap();
        let state = common::terminals();
        state.set_output_stall_timeout(stall);
        let acking = Arc::new(AtomicBool::new(true));
        let owed = Arc::new(Mutex::new(Vec::new()));
        let received = Arc::new(AtomicUsize::new(0));
        let stale = Arc::new(AtomicUsize::new(0));
        let record = Arc::new(AtomicBool::new(false));
        let recorded = Arc::new(Mutex::new(Vec::new()));
        let (ack_state, ack_on, ack_owed, ack_received, ack_stale, ack_record, ack_recorded) = (
            state.clone(),
            acking.clone(),
            owed.clone(),
            received.clone(),
            stale.clone(),
            record.clone(),
            recorded.clone(),
        );
        app.listen("terminal-output", move |event| {
            let data: serde_json::Value = serde_json::from_str(event.payload()).unwrap();
            let id = data["id"].as_str().unwrap().to_string();
            let decoded = STANDARD.decode(data["data_b64"].as_str().unwrap()).unwrap();
            let bytes = decoded.len();
            assert_eq!(data["bytes"].as_u64(), Some(bytes as u64));
            ack_received.fetch_add(bytes, Ordering::SeqCst);
            if ack_record.load(Ordering::SeqCst) {
                ack_recorded.lock().unwrap().extend_from_slice(&decoded);
            }
            if ack_on.load(Ordering::SeqCst) {
                // A chunk in flight when its session was detached is acked
                // after the detach forgave the window, and refused — as the
                // real view's late ack is. Anything else must be accepted.
                if let Err(error) = acknowledge_output(&ack_state, &id, bytes) {
                    assert!(
                        error.contains("Invalid terminal output acknowledgement"),
                        "{error}"
                    );
                    ack_stale.fetch_add(1, Ordering::SeqCst);
                }
            } else {
                ack_owed.lock().unwrap().push((id, bytes));
            }
        });
        let losses = Arc::new(Mutex::new(Vec::new()));
        let seen = losses.clone();
        app.listen("terminal-loss", move |event| {
            seen.lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap());
        });
        let (send, exits) = mpsc::channel();
        app.listen("terminal-exit", move |event| {
            let _ = send.send(serde_json::from_str(event.payload()).unwrap());
        });
        View {
            app,
            state,
            acking,
            owed,
            received,
            stale,
            record,
            recorded,
            losses,
            exits,
        }
    }

    /// The window comes back: repay everything held, then keep up.
    fn catch_up(&self) {
        self.acking.store(true, Ordering::SeqCst);
        for (id, bytes) in self.owed.lock().unwrap().drain(..) {
            // A session detached meanwhile forgave its credit; refusing the
            // stale repayment is correct, not a failure.
            let _ = acknowledge_output(&self.state, &id, bytes);
        }
    }

    /// A shell that floods output forever and records its pid.
    fn flood(&self, dir: &std::path::Path, name: &str) -> (String, i32) {
        let pidfile = dir.join(format!("{name}.pid"));
        let script = format!(
            "echo $$ > '{}'; while :; do printf '%04096d\\n' 0; done",
            pidfile.display()
        );
        let session = spawn_session(
            self.app.handle(),
            &self.state,
            dir.to_str().unwrap(),
            24,
            80,
            Some("/bin/sh".into()),
            Some(vec!["-c".into(), script]),
            None,
            waylode_lib::terminal::OutputSink::events(self.app.handle()),
        )
        .unwrap();
        (session.id, read_pid(&pidfile, Duration::from_secs(5)))
    }
}

fn alive(pid: i32) -> bool {
    // SAFETY: signal 0 only probes for existence and permission.
    unsafe { libc::kill(pid, 0) == 0 }
}

fn read_pid(path: &std::path::Path, within: Duration) -> i32 {
    let deadline = Instant::now() + within;
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            if let Ok(pid) = text.trim().parse::<i32>() {
                return pid;
            }
        }
        assert!(Instant::now() < deadline, "the shell never wrote its pid");
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn wait_until(within: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    while Instant::now() < deadline {
        if done() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    done()
}

/// The counter's value once it has not moved for `hold`, or `None` if it was
/// still moving when `within` ran out.
fn settled_count(counter: &AtomicUsize, hold: Duration, within: Duration) -> Option<usize> {
    let deadline = Instant::now() + within;
    let mut last = counter.load(Ordering::SeqCst);
    let mut since = Instant::now();
    while Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(20));
        let now = counter.load(Ordering::SeqCst);
        if now != last {
            last = now;
            since = Instant::now();
        } else if since.elapsed() >= hold {
            return Some(last);
        }
    }
    None
}

/// The reported defect. Before the fix the stall killed the shell with
/// "renderer did not acknowledge output" and this exit arrived.
#[test]
fn a_view_that_stops_acknowledging_does_not_end_the_session() {
    let _serial = serial();
    let view = View::new(Duration::from_millis(200));
    let _cleanup = TerminalCleanup(view.state.clone());
    let dir = repo();
    let (id, pid) = view.flood(dir.path(), "flood");

    view.acking.store(false, Ordering::SeqCst);
    // Many stall timeouts' worth of an unpainted, flooding session.
    std::thread::sleep(Duration::from_secs(3));
    if let Ok(exit) = view.exits.try_recv() {
        panic!("a slow view ended the session: {exit}");
    }
    assert!(
        alive(pid),
        "the process must survive a view that fell behind"
    );
    let losses = view.losses.lock().unwrap().clone();
    assert_eq!(
        losses.len(),
        1,
        "one notice per stall, not one per chunk: {losses:?}"
    );
    assert_eq!(losses[0]["id"], id.as_str());

    // The window comes back; delivery resumes without anyone restarting it.
    view.catch_up();
    let before = view.received.load(Ordering::SeqCst);
    assert!(
        wait_until(Duration::from_secs(5), || view
            .received
            .load(Ordering::SeqCst)
            > before + 512 * 1024),
        "output resumes once the view repays its window"
    );
    assert!(alive(pid));
    assert_eq!(
        view.stale.load(Ordering::SeqCst),
        0,
        "with no detach, every acknowledgement is exact"
    );
    kill_session(&view.state, &id, KillOrigin::Unspecified).unwrap();
    let exit = view.exits.recv_timeout(Duration::from_secs(5)).unwrap();
    assert_eq!(exit["id"], id.as_str());
    assert!(wait_until(Duration::from_secs(2), || !alive(pid)));
}

/// A view that goes away without Close leaves the process running and
/// listed as detached; a new view takes it over and is delivered to again.
#[test]
fn detaching_leaves_the_process_running_and_attach_takes_it_back() {
    let _serial = serial();
    let view = View::new(Duration::from_millis(200));
    let _cleanup = TerminalCleanup(view.state.clone());
    let dir = repo();
    let (id, pid) = view.flood(dir.path(), "detach");

    assert!(detach_session(&view.state, &id).unwrap());
    let listed = list_sessions(&view.state).unwrap();
    assert!(
        listed.iter().any(|s| s.id == id && s.detached),
        "{listed:?}"
    );
    // Nothing is delivered and nothing waits: the flood keeps running.
    // Delivery that was already in flight lands, then stops: wait for the
    // count to hold still across consecutive polls rather than for a fixed
    // time. A session still delivered after detach either never settles
    // (and fails here) or moves inside the window below; it cannot pass by
    // luck of timing.
    let quiet = settled_count(
        &view.received,
        Duration::from_millis(200),
        Duration::from_secs(5),
    )
    .expect("a detached session kept delivering output");
    // Then hold the line over a bounded window, stopping at the first byte.
    let window = Instant::now() + Duration::from_secs(1);
    while Instant::now() < window {
        assert_eq!(
            view.received.load(Ordering::SeqCst),
            quiet,
            "a detached session is not delivered"
        );
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(alive(pid));
    assert!(view.exits.try_recv().is_err());

    attach_session(
        &view.state,
        &id,
        30,
        100,
        waylode_lib::terminal::OutputSink::events(view.app.handle()),
    )
    .unwrap();
    assert!(wait_until(Duration::from_secs(5), || view
        .received
        .load(Ordering::SeqCst)
        > quiet + 64 * 1024));
    // Detaching twice, or an id that has ended, is not an error.
    assert!(detach_session(&view.state, &id).unwrap());
    assert!(detach_session(&view.state, &id).unwrap());
    assert!(!detach_session(&view.state, "term-missing").unwrap());
    kill_session(&view.state, &id, KillOrigin::Unspecified).unwrap();
    assert!(wait_until(Duration::from_secs(2), || !alive(pid)));
    assert!(!detach_session(&view.state, &id).unwrap());
}

/// Stress: many flooding sessions, a view that stalls and recovers
/// repeatedly, detaches and attaches racing the reader. Nothing ends that
/// was not closed, and closing everything frees every slot.
#[test]
fn stalls_detaches_and_attaches_under_load_never_end_a_session() {
    let _serial = serial();
    const SESSIONS: usize = 12;
    let view = View::new(Duration::from_millis(50));
    let _cleanup = TerminalCleanup(view.state.clone());
    let dir = repo();
    let sessions: Vec<(String, i32)> = (0..SESSIONS)
        .map(|n| view.flood(dir.path(), &format!("s{n}")))
        .collect();

    for round in 0..6 {
        view.acking.store(false, Ordering::SeqCst);
        std::thread::sleep(Duration::from_millis(250));
        for (n, (id, _)) in sessions.iter().enumerate() {
            if (n + round) % 3 == 0 {
                assert!(detach_session(&view.state, id).unwrap());
            }
        }
        view.catch_up();
        for (n, (id, _)) in sessions.iter().enumerate() {
            if (n + round) % 3 == 0 {
                attach_session(
                    &view.state,
                    id,
                    24,
                    80 + round as u16,
                    waylode_lib::terminal::OutputSink::events(view.app.handle()),
                )
                .unwrap();
            }
        }
        std::thread::sleep(Duration::from_millis(150));
    }
    if let Ok(exit) = view.exits.try_recv() {
        panic!("a session ended that nobody closed: {exit}");
    }
    for (_, pid) in &sessions {
        assert!(alive(*pid));
    }
    waylode_lib::terminal::shutdown_sessions(&view.state).unwrap();
    for (_, pid) in &sessions {
        assert!(wait_until(Duration::from_secs(2), || !alive(*pid)));
    }
    assert!(list_sessions(&view.state).unwrap().is_empty());
}

fn transcript_ends_with(state: &TerminalSessions, id: &str, suffix: &[u8]) -> bool {
    match session_transcript(state, id, 65_536, false, None) {
        Ok(TranscriptRead::Found(tail)) => STANDARD
            .decode(&tail.data_b64)
            .map(|bytes| bytes.ends_with(suffix))
            .unwrap_or(false),
        _ => false,
    }
}

/// S2-11 (under RING_BYTES): a non-repainting process that prints while no view
/// holds the session replays the exact bytes on reattach and emits no loss
/// notice.
#[test]
fn detached_non_repainting_output_under_ring_replays_exact_bytes_without_loss() {
    let _serial = serial();
    const PAYLOAD_FILL: usize = 16 * 1024;
    let view = View::new(Duration::from_secs(2));
    let _cleanup = TerminalCleanup(view.state.clone());
    let dir = repo();
    let ready = dir.path().join("ready");
    let go = dir.path().join("go");
    let done = dir.path().join("done");
    let script = format!(
        "trap '' WINCH; : > '{ready}'; while [ ! -e '{go}' ]; do sleep 0.02; done; \
         printf 'DETACHED-START:'; dd if=/dev/zero bs={fill} count=1 2>/dev/null | tr '\\000' m; \
         printf ':DETACHED-END'; : > '{done}'; sleep 300",
        ready = ready.display(),
        go = go.display(),
        fill = PAYLOAD_FILL,
        done = done.display(),
    );
    let spawned = spawn_session(
        view.app.handle(),
        &view.state,
        dir.path().to_str().unwrap(),
        24,
        80,
        Some("/bin/sh".into()),
        Some(vec!["-c".into(), script]),
        None,
        OutputSink::events(view.app.handle()),
    )
    .unwrap();
    assert!(wait_until(Duration::from_secs(5), || ready.exists()));
    assert!(detach_session(&view.state, &spawned.id).unwrap());

    view.recorded.lock().unwrap().clear();
    view.losses.lock().unwrap().clear();
    view.record.store(true, Ordering::SeqCst);

    std::fs::write(&go, b"").unwrap();
    assert!(
        wait_until(Duration::from_secs(10), || done.exists()
            && transcript_ends_with(&view.state, &spawned.id, b":DETACHED-END")),
        "detached child never flushed its payload to the host"
    );
    assert!(
        view.recorded.lock().unwrap().is_empty(),
        "detached session must not deliver output before reattach"
    );

    attach_session(
        &view.state,
        &spawned.id,
        24,
        80,
        OutputSink::events(view.app.handle()),
    )
    .unwrap();

    assert!(
        wait_until(Duration::from_secs(5), || {
            let bytes = view.recorded.lock().unwrap();
            let mut vt = waylode_vt::VtCore::new(24, 80, 10_000);
            vt.feed(&bytes);
            let joined = vt.logical_lines().join("\n");
            joined.contains("DETACHED-START:") && joined.contains(":DETACHED-END")
        }),
        "reattach never restored detached output via VT snapshot (got {} bytes)",
        view.recorded.lock().unwrap().len()
    );

    let losses = view.losses.lock().unwrap();
    assert!(
        !losses.iter().any(|event| {
            event["id"] == spawned.id.as_str()
                && event["message"]
                    .as_str()
                    .is_some_and(|msg| msg.starts_with("Output while detached was not kept"))
        }),
        "unexpected detached-loss notice: {losses:?}"
    );
    drop(losses);

    kill_session(&view.state, &spawned.id, KillOrigin::Unspecified).unwrap();
}

/// With `waylode-vt`, writing > 1 MiB of detached output within the configured
/// scrollback row cap restores scrollback beyond 512 KiB cleanly on reattach
/// without firing a detached-loss warning or deadlocking on `OUTPUT_WINDOW`.
#[test]
fn detached_non_repainting_output_past_ring_restores_scrollback_without_loss() {
    let _serial = serial();
    let view = View::new(Duration::from_secs(2));
    let _cleanup = TerminalCleanup(view.state.clone());
    let dir = repo();
    let ready = dir.path().join("ready");
    let go = dir.path().join("go");
    let done = dir.path().join("done");
    // 8,500 lines * ~140 bytes (SGR + 72 chars) > 1.1 MiB (> 512 KiB) while
    // fitting inside the 10,000-row VtCore scrollback cap.
    let script = format!(
        "trap '' WINCH; : > '{ready}'; while [ ! -e '{go}' ]; do sleep 0.02; done; \
         i=0; while [ $i -lt 8500 ]; do \
           printf '\\033[32mLINE-%05d\\033[0m \\033[36mpayload-padding-0123456789-abcdef-0123456789-xyz\\033[0m\\n' \"$i\"; \
           i=$((i + 1)); \
         done; \
         printf 'DETACHED-TAIL-END'; : > '{done}'; sleep 300",
        ready = ready.display(),
        go = go.display(),
        done = done.display(),
    );
    let spawned = spawn_session(
        view.app.handle(),
        &view.state,
        dir.path().to_str().unwrap(),
        24,
        80,
        Some("/bin/sh".into()),
        Some(vec!["-c".into(), script]),
        None,
        OutputSink::events(view.app.handle()),
    )
    .unwrap();
    assert!(wait_until(Duration::from_secs(5), || ready.exists()));
    assert!(detach_session(&view.state, &spawned.id).unwrap());

    view.recorded.lock().unwrap().clear();
    view.losses.lock().unwrap().clear();
    view.record.store(true, Ordering::SeqCst);

    std::fs::write(&go, b"").unwrap();
    assert!(
        wait_until(Duration::from_secs(30), || done.exists()
            && transcript_ends_with(
                &view.state,
                &spawned.id,
                b"DETACHED-TAIL-END"
            )),
        "detached child never flushed >1 MiB payload to the host"
    );
    assert!(
        view.recorded.lock().unwrap().is_empty(),
        "detached session must not deliver output before reattach"
    );

    attach_session(
        &view.state,
        &spawned.id,
        24,
        80,
        OutputSink::events(view.app.handle()),
    )
    .unwrap();

    assert!(
        wait_until(Duration::from_secs(10), || {
            let bytes = view.recorded.lock().unwrap();
            let mut vt = waylode_vt::VtCore::new(24, 80, 10_000);
            vt.feed(&bytes);
            let lines = vt.logical_lines();
            lines.iter().any(|l| l.starts_with("LINE-00000 "))
                && lines.iter().any(|l| l.contains("DETACHED-TAIL-END"))
        }),
        "reattach did not restore scrollback beyond 512 KiB (got {} bytes)",
        view.recorded.lock().unwrap().len()
    );

    let losses = view.losses.lock().unwrap();
    assert!(
        !losses.iter().any(|event| {
            event["id"] == spawned.id.as_str()
                && event["message"]
                    .as_str()
                    .is_some_and(|msg| msg.starts_with("Output while detached was not kept"))
        }),
        "unexpected detached-loss notice for retained scrollback: {losses:?}"
    );
    drop(losses);

    kill_session(&view.state, &spawned.id, KillOrigin::Unspecified).unwrap();
}

/// Alternate screen, bracketed paste, mouse tracking, hidden cursor, and window
/// title must all survive detach and reattach intact.
#[test]
fn detached_tui_modes_alt_screen_cursor_and_title_survive_reattach() {
    let _serial = serial();
    let view = View::new(Duration::from_secs(2));
    let _cleanup = TerminalCleanup(view.state.clone());
    let dir = repo();
    let ready = dir.path().join("ready");
    let script = format!(
        "trap '' WINCH; \
         printf 'primary-history-line\\n'; \
         printf '\\033]0;Waylode TUI Title\\007'; \
         printf '\\033[?1049h\\033[?2004h\\033[?1003h\\033[?1006h\\033[?25l'; \
         printf '\\033[2;4HALT-SCREEN-BODY'; \
         : > '{ready}'; sleep 300",
        ready = ready.display(),
    );
    let spawned = spawn_session(
        view.app.handle(),
        &view.state,
        dir.path().to_str().unwrap(),
        24,
        80,
        Some("/bin/sh".into()),
        Some(vec!["-c".into(), script]),
        None,
        OutputSink::events(view.app.handle()),
    )
    .unwrap();
    assert!(wait_until(Duration::from_secs(5), || ready.exists()
        && transcript_ends_with(
            &view.state,
            &spawned.id,
            b"ALT-SCREEN-BODY"
        )));
    assert!(detach_session(&view.state, &spawned.id).unwrap());

    view.recorded.lock().unwrap().clear();
    view.record.store(true, Ordering::SeqCst);

    attach_session(
        &view.state,
        &spawned.id,
        24,
        80,
        OutputSink::events(view.app.handle()),
    )
    .unwrap();

    assert!(
        wait_until(Duration::from_secs(5), || {
            !view.recorded.lock().unwrap().is_empty()
        }),
        "reattach delivered no snapshot"
    );

    let snapshot = view.recorded.lock().unwrap().clone();
    let mut vt = waylode_vt::VtCore::new(24, 80, 10_000);
    vt.feed(&snapshot);
    let mode = *vt.term().mode();
    use waylode_vt::alacritty_terminal::term::TermMode;
    assert!(mode.contains(TermMode::ALT_SCREEN), "ALT_SCREEN lost");
    assert!(
        mode.contains(TermMode::BRACKETED_PASTE),
        "BRACKETED_PASTE lost"
    );
    assert!(mode.contains(TermMode::MOUSE_MOTION), "MOUSE_MOTION lost");
    assert!(mode.contains(TermMode::SGR_MOUSE), "SGR_MOUSE lost");
    assert!(
        !mode.contains(TermMode::SHOW_CURSOR),
        "cursor should be hidden"
    );
    assert_eq!(vt.title().as_deref(), Some("Waylode TUI Title"));
    assert!(vt
        .logical_lines()
        .iter()
        .any(|l| l.contains("ALT-SCREEN-BODY")));

    kill_session(&view.state, &spawned.id, KillOrigin::Unspecified).unwrap();
}

/// Reattaching while a DEC 2026 synchronized update is open closes the sync
/// boundary cleanly via `VtCore::stop_sync` without corrupting live bytes.
#[test]
fn reattach_during_open_dec_2026_sync_closes_cleanly_without_corrupting_live_bytes() {
    let _serial = serial();
    let view = View::new(Duration::from_secs(2));
    let _cleanup = TerminalCleanup(view.state.clone());
    let dir = repo();
    let opened = dir.path().join("opened");
    let resume = dir.path().join("resume");
    let done = dir.path().join("done");
    let script = format!(
        "trap '' WINCH; \
         printf 'BEFORE-SYNC\\n'; \
         printf '\\033[?2026hSYNC-HELD'; \
         : > '{opened}'; \
         while [ ! -e '{resume}' ]; do sleep 0.02; done; \
         printf '-LIVE-TAIL\\033[?2026l\\nAFTER-SYNC\\n'; \
         : > '{done}'; sleep 300",
        opened = opened.display(),
        resume = resume.display(),
        done = done.display(),
    );
    let spawned = spawn_session(
        view.app.handle(),
        &view.state,
        dir.path().to_str().unwrap(),
        24,
        80,
        Some("/bin/sh".into()),
        Some(vec!["-c".into(), script]),
        None,
        OutputSink::events(view.app.handle()),
    )
    .unwrap();
    assert!(wait_until(Duration::from_secs(5), || opened.exists()
        && transcript_ends_with(&view.state, &spawned.id, b"SYNC-HELD")));
    assert!(detach_session(&view.state, &spawned.id).unwrap());

    view.recorded.lock().unwrap().clear();
    view.record.store(true, Ordering::SeqCst);

    attach_session(
        &view.state,
        &spawned.id,
        24,
        80,
        OutputSink::events(view.app.handle()),
    )
    .unwrap();
    std::fs::write(&resume, b"").unwrap();
    assert!(wait_until(Duration::from_secs(5), || done.exists()));

    assert!(
        wait_until(Duration::from_secs(5), || {
            let bytes = view.recorded.lock().unwrap();
            let mut vt = waylode_vt::VtCore::new(24, 80, 10_000);
            vt.feed(&bytes);
            let joined = vt.logical_lines().join("\n");
            joined.contains("BEFORE-SYNC")
                && joined.contains("SYNC-HELD-LIVE-TAIL")
                && joined.contains("AFTER-SYNC")
        }),
        "open DEC 2026 sync reattach corrupted stream"
    );

    kill_session(&view.state, &spawned.id, KillOrigin::Unspecified).unwrap();
}
