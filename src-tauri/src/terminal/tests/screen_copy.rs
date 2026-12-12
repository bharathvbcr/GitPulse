//! Verifies host-driven reattach (`engine_reattach_session`) emits
//! `TerminalLossPayload::screen_reset` strictly ahead of RIS (`\x1bc`) + replay
//! bytes, while fresh takeovers (`engine_attach_session`) emit neither, and
//! `TerminalLossPayload::checked` validates `SCREEN_RESET_KIND`.

use super::{init_test_repo, wait_until};
use crate::terminal::*;
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Debug, Clone, PartialEq, Eq)]
enum OrderedEvent {
    Loss(TerminalLossPayload),
    Output(Vec<u8>),
}

struct OrderedEvents {
    log: Arc<Mutex<Vec<OrderedEvent>>>,
}

impl SessionEvents for OrderedEvents {
    fn loss(&self, payload: TerminalLossPayload) {
        self.log.lock().unwrap().push(OrderedEvent::Loss(payload));
    }
    fn notice(&self, _notice: crate::alerts::Notice) {}
    fn scan_drops(&self, _dropped: u64) {}
    fn exit(&self, _ended: SessionEnded) {}
}

fn ordered_sink(log: Arc<Mutex<Vec<OrderedEvent>>>) -> OutputSink {
    OutputSink::from_fn(move |_, bytes| {
        if let Some(bytes) = bytes {
            log.lock()
                .unwrap()
                .push(OrderedEvent::Output(bytes.to_vec()));
        }
        Ok(())
    })
}

fn output_text(log: &Arc<Mutex<Vec<OrderedEvent>>>) -> String {
    let bytes: Vec<u8> = log
        .lock()
        .unwrap()
        .iter()
        .filter_map(|e| match e {
            OrderedEvent::Output(b) => Some(b.as_slice()),
            OrderedEvent::Loss(_) => None,
        })
        .flatten()
        .copied()
        .collect();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn spawn_ordered(
    engine: &Engine,
    session_id: &str,
) -> (
    tempfile::TempDir,
    TerminalSpawned,
    Arc<Mutex<Vec<OrderedEvent>>>,
) {
    let dir = tempfile::tempdir().unwrap();
    init_test_repo(dir.path());
    let log = Arc::new(Mutex::new(Vec::new()));
    let events: Arc<dyn SessionEvents> = Arc::new(OrderedEvents { log: log.clone() });
    let request = SpawnRequest {
        session_id: session_id.to_owned(),
        place: Place::Repo {
            repo_path: dir.path().to_str().unwrap().to_owned(),
            start_dir: None,
        },
        rows: 24,
        cols: 80,
        program: Some("/bin/sh".into()),
        args: Some(vec![
            "-c".into(),
            "echo screen_copy_ready; while :; do sleep 0.05; done".into(),
        ]),
        env: None,
        run_id: None,
        parent_session_id: None,
        child_launcher: None,
        child_title: None,
        token_hash_hex: None,
        isolation: None,
    };
    let started = engine_start_unobserved(engine, request, ordered_sink(log.clone()), events)
        .expect("spawn session");
    (dir, started.spawned, log)
}

#[test]
fn reattach_emits_screen_reset_strictly_before_ris_and_replay_bytes() {
    let engine = Engine::default();
    let (_dir, spawned, log) = spawn_ordered(&engine, "term-1-1");
    assert!(
        wait_until(Duration::from_secs(10), || {
            output_text(&log).contains("screen_copy_ready")
        }),
        "session must print ready marker"
    );
    assert!(engine_detach_session(&engine, &spawned.id).unwrap());

    log.lock().unwrap().clear();
    let (reattached, rows, cols) =
        engine_reattach_session(&engine, &spawned.id, ordered_sink(log.clone()))
            .expect("reattach must succeed");
    assert_eq!(reattached.id, spawned.id);
    assert_eq!((rows, cols), (24, 80));

    let events = log.lock().unwrap().clone();
    let _ = engine_kill_session(&engine, &spawned.id);

    let reset_pos = events
        .iter()
        .position(|e| matches!(e, OrderedEvent::Loss(p) if p.is_screen_reset()))
        .expect("reattach must emit TerminalLossPayload::screen_reset");
    let first_output_pos = events
        .iter()
        .position(|e| matches!(e, OrderedEvent::Output(_)))
        .expect("reattach must emit replay output bytes");
    assert!(
        reset_pos < first_output_pos,
        "screen_reset (at {reset_pos}) must precede RIS output bytes (at {first_output_pos}): {events:?}"
    );

    let first_bytes = match &events[first_output_pos] {
        OrderedEvent::Output(b) => b.as_slice(),
        OrderedEvent::Loss(_) => unreachable!(),
    };
    assert!(
        first_bytes.starts_with(b"\x1bc"),
        "first reattach output chunk must begin with RIS (\\x1bc), got {first_bytes:?}"
    );
    assert!(
        output_text(&log).contains("screen_copy_ready"),
        "replay must include prior terminal output"
    );
}

#[test]
fn fresh_attach_does_not_emit_screen_reset_or_ris() {
    let engine = Engine::default();
    let (_dir, spawned, log) = spawn_ordered(&engine, "term-1-2");
    assert!(
        wait_until(Duration::from_secs(10), || {
            output_text(&log).contains("screen_copy_ready")
        }),
        "session must print ready marker"
    );
    assert!(engine_detach_session(&engine, &spawned.id).unwrap());

    log.lock().unwrap().clear();
    engine_attach_session(&engine, &spawned.id, 24, 80, ordered_sink(log.clone()))
        .expect("fresh attach must succeed");

    let events = log.lock().unwrap().clone();
    let _ = engine_kill_session(&engine, &spawned.id);

    assert!(
        !events
            .iter()
            .any(|e| matches!(e, OrderedEvent::Loss(p) if p.is_screen_reset())),
        "fresh attach must not emit screen_reset: {events:?}"
    );
    let first_output = events.iter().find_map(|e| match e {
        OrderedEvent::Output(b) => Some(b.as_slice()),
        OrderedEvent::Loss(_) => None,
    });
    assert!(
        first_output.is_some_and(|b| !b.starts_with(b"\x1bc")),
        "fresh attach must not prepend RIS: {first_output:?}"
    );
}

#[test]
fn terminal_loss_payload_checked_validates_screen_reset_kind() {
    let notice = TerminalLossPayload::notice("term-1", "redrawn")
        .checked()
        .expect("notice payload must validate");
    assert_eq!(notice.kind, None);
    assert!(!notice.is_screen_reset());

    let reset = TerminalLossPayload::screen_reset("term-1")
        .checked()
        .expect("screen_reset payload must validate");
    assert_eq!(reset.kind.as_deref(), Some(SCREEN_RESET_KIND));
    assert!(reset.is_screen_reset());

    let invalid = TerminalLossPayload {
        id: "term-1".into(),
        message: String::new(),
        kind: Some("bogus_kind".into()),
    };
    assert!(
        invalid.checked().is_err(),
        "unknown loss kind must be rejected across the host boundary"
    );
}
