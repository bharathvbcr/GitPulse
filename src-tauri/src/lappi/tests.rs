// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The caller contract, attacked from the outside: a fake agent on a real Unix
//! socket for every outcome and every way a reply can go wrong, the admission
//! rule, the record writer's caps and permissions, and the records themselves
//! against the contract's checker when its binary is available.

use super::client::{self, NotAskedReason, Outcome, UnavailableReason, MAX_PAYLOAD_BYTES};
use super::record::{self, Appended, Pending, Store};
use super::{consult, consult_gated, observe_commit, record_outcome_gated, Consult, Transport};
use crate::ai::commit_brief::{self, CommitDraft};

use std::collections::BTreeSet;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

const ID: &str = "0123456789abcdef0123456789abcdef";
const DEADLINE: Duration = Duration::from_secs(2);

const ANSWER_FIX: &str = r#"{"status":"ok","schema_version":1,"backend":"qd-metal/qwen3.5-2b-base/tessl","degraded":false,"slots":{"commit_type":{"value":"fix","conformal_set":["fix"],"score":0.8,"noul":false,"degraded":false}}}"#;
const ANSWER_NOUL: &str = r#"{"status":"ok","schema_version":1,"backend":"qd-metal/qwen3.5-2b-base/tessl","degraded":false,"slots":{"commit_type":{"value":null,"conformal_set":null,"score":0.01,"noul":true,"degraded":false}}}"#;
const ANSWER_DEGRADED: &str = r#"{"status":"ok","schema_version":1,"backend":"reference-deterministic-v1","degraded":true,"slots":{"commit_type":{"value":"fix","conformal_set":["fix"],"score":0.7,"noul":false,"degraded":true}}}"#;
const ANSWER_WIP: &str = r#"{"status":"ok","schema_version":1,"backend":"qd-metal/qwen3.5-2b-base/tessl","degraded":false,"slots":{"commit_type":{"value":"wip","conformal_set":["wip"],"score":0.8,"noul":false,"degraded":false}}}"#;
const REFUSED: &str = r#"{"status":"refused","schema_version":1,"refusal":{"kind":"task_not_trained","task":"gitpulse.commit_type","available":["code.defect_class"]},"message":"not trained"}"#;
const ERROR: &str = r#"{"status":"error","schema_version":1,"error":{"kind":"overloaded","limit":8},"message":"busy"}"#;

/* ── a fake agent ─────────────────────────────────────────────────────────── */

/// A listener under `/tmp`: macOS caps `sun_path` at 104 bytes, and a
/// session's `$TMPDIR` alone can be longer than that.
fn socket_dir() -> tempfile::TempDir {
    tempfile::Builder::new()
        .prefix("lappi")
        .tempdir_in("/tmp")
        .expect("a temp dir under /tmp")
}

struct Agent {
    _dir: tempfile::TempDir,
    path: PathBuf,
    requests: std::sync::mpsc::Receiver<Vec<u8>>,
}

/// Accept one connection, read its request line, hand it to the test, then
/// behave as `behave` says.
fn agent(behave: impl FnOnce(UnixStream) + Send + 'static) -> Agent {
    let dir = socket_dir();
    let path = dir.path().join("qd.sock");
    let listener = crate::procguard::with_inheritance_lock(|| UnixListener::bind(&path))
        .expect("the fake agent binds");
    let (tx, requests) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let Ok((stream, _)) = listener.accept() else {
            return;
        };
        let mut line = Vec::new();
        if let Ok(reader) = stream.try_clone() {
            let _ = BufReader::new(reader).read_until(b'\n', &mut line);
        }
        let _ = tx.send(line);
        behave(stream);
    });
    Agent {
        _dir: dir,
        path,
        requests,
    }
}

fn replying(reply: &'static str) -> Agent {
    agent(move |mut stream| {
        let _ = stream.write_all(reply.as_bytes());
        let _ = stream.write_all(b"\n");
    })
}

fn request_line() -> Vec<u8> {
    super::request::commit_type_request(b"diff --git a/x b/x\n", ID).expect("small request")
}

fn unavailable(reason: UnavailableReason) -> Outcome {
    Outcome::Unavailable { reason }
}

/* ── the six outcomes over a real socket ──────────────────────────────────── */

#[test]
fn an_answer_is_model_answered_and_the_request_arrives_whole() {
    let agent = replying(ANSWER_FIX);
    let outcome = client::ask(&agent.path, &request_line(), DEADLINE);
    assert_eq!(outcome.reading(), "model_answered");
    assert_eq!(outcome.chosen("commit_type"), Some("fix"));

    let sent = agent
        .requests
        .recv_timeout(DEADLINE)
        .expect("request captured");
    assert_eq!(sent.last(), Some(&b'\n'), "one framed line");
    let request: Value = serde_json::from_slice(&sent[..sent.len() - 1]).expect("JSON request");
    assert_eq!(request["task"], "gitpulse.commit_type");
    assert_eq!(
        request["example_id"],
        format!("gitpulse:gitpulse.commit_type:{ID}")
    );
}

#[test]
fn a_reply_written_at_accept_is_read_even_when_the_request_write_fails() {
    // `qd serve` over its connection cap writes `overloaded` the moment it
    // accepts, then closes without reading. The request then meets a closed
    // socket (and macOS refuses SO_SNDTIMEO/SO_RCVTIMEO on it with EINVAL), but
    // the reply is already in the receive buffer and must be the outcome.
    // Repeated so the race lands both ways.
    for round in 0..30 {
        let dir = socket_dir();
        let path = dir.path().join("qd.sock");
        let listener =
            crate::procguard::with_inheritance_lock(|| UnixListener::bind(&path)).expect("binds");
        let refuser = thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accepts");
            stream.write_all(ERROR.as_bytes()).expect("writes");
            stream.write_all(b"\n").expect("writes");
            let _ = stream.shutdown(std::net::Shutdown::Both);
        });
        // Larger than a Unix socket buffer, so the write cannot complete
        // before the close.
        let request = vec![b' '; 512 * 1024];
        let outcome = client::ask(&path, &request, DEADLINE);
        refuser.join().expect("refuser thread");
        assert_eq!(
            outcome.reading(),
            "backend_failed",
            "round {round}: {outcome:?}"
        );
    }
}

#[test]
fn every_slot_noul_is_model_abstained() {
    let agent = replying(ANSWER_NOUL);
    assert_eq!(
        client::ask(&agent.path, &request_line(), DEADLINE).reading(),
        "model_abstained"
    );
}

#[test]
fn a_degraded_answer_is_model_abstained_whatever_its_slots_say() {
    let agent = replying(ANSWER_DEGRADED);
    let outcome = client::ask(&agent.path, &request_line(), DEADLINE);
    assert_eq!(outcome.reading(), "model_abstained");
    assert_eq!(outcome.chosen("commit_type"), None);
}

#[test]
fn a_refusal_is_request_refused_with_its_kind() {
    let agent = replying(REFUSED);
    assert_eq!(
        client::ask(&agent.path, &request_line(), DEADLINE),
        Outcome::RequestRefused {
            kind: "task_not_trained".into()
        }
    );
}

#[test]
fn a_backend_error_is_backend_failed_with_its_kind() {
    let agent = replying(ERROR);
    assert_eq!(
        client::ask(&agent.path, &request_line(), DEADLINE),
        Outcome::BackendFailed {
            kind: "overloaded".into()
        }
    );
}

#[test]
fn no_socket_is_socket_not_found() {
    let dir = socket_dir();
    assert_eq!(
        client::ask(&dir.path().join("absent.sock"), &request_line(), DEADLINE),
        unavailable(UnavailableReason::SocketNotFound)
    );
}

#[test]
fn a_socket_nobody_listens_on_is_connect_refused() {
    let dir = socket_dir();
    let path = dir.path().join("stale.sock");
    crate::test_support::dead_socket(&path);
    assert!(path.exists(), "the stale socket file stays behind");
    assert_eq!(
        client::ask(&path, &request_line(), DEADLINE),
        unavailable(UnavailableReason::ConnectRefused)
    );
}

#[test]
fn a_line_over_the_cap_is_not_asked_and_never_connects() {
    let dir = socket_dir();
    // No listener at all: had it tried to connect, this would be socket_not_found.
    let line = vec![b'x'; MAX_PAYLOAD_BYTES + 1];
    assert_eq!(
        client::ask(&dir.path().join("absent.sock"), &line, DEADLINE),
        Outcome::NotAsked {
            reason: NotAskedReason::OverPayloadCap
        }
    );
}

#[test]
fn a_zero_deadline_is_refused_before_connecting() {
    let dir = socket_dir();
    assert_eq!(
        client::ask(
            &dir.path().join("absent.sock"),
            &request_line(),
            Duration::ZERO
        ),
        unavailable(UnavailableReason::Deadline)
    );
}

/* ── the deadline is one deadline ─────────────────────────────────────────── */

#[test]
fn a_dripping_agent_cannot_hold_the_caller_past_the_whole_exchange_deadline() {
    // A byte every 150 ms resets any per-read timeout forever; only a deadline
    // over the whole exchange ends this.
    let agent = agent(|mut stream| {
        for _ in 0..40 {
            if stream.write_all(b"x").is_err() {
                return;
            }
            thread::sleep(Duration::from_millis(150));
        }
    });
    let started = Instant::now();
    let outcome = client::ask(&agent.path, &request_line(), Duration::from_millis(500));
    let elapsed = started.elapsed();
    assert_eq!(outcome, unavailable(UnavailableReason::Deadline));
    assert!(
        elapsed < crate::test_support::coverage_relaxed(Duration::from_millis(1500)),
        "held for {elapsed:?} by a dripping agent"
    );
}

#[test]
fn an_agent_that_accepts_and_never_writes_is_a_deadline() {
    let agent = agent(|stream| {
        thread::sleep(Duration::from_secs(2));
        drop(stream);
    });
    let started = Instant::now();
    let outcome = client::ask(&agent.path, &request_line(), Duration::from_millis(300));
    assert_eq!(outcome, unavailable(UnavailableReason::Deadline));
    assert!(started.elapsed() < crate::test_support::coverage_relaxed(Duration::from_millis(1500)));
}

#[test]
fn a_close_before_the_newline_is_closed_without_reply() {
    let agent = agent(|mut stream| {
        let _ = stream.write_all(br#"{"status":"ok","schema_version":1"#);
    });
    assert_eq!(
        client::ask(&agent.path, &request_line(), DEADLINE),
        unavailable(UnavailableReason::ClosedWithoutReply)
    );
}

#[test]
fn a_close_with_no_bytes_is_closed_without_reply() {
    let agent = agent(drop);
    assert_eq!(
        client::ask(&agent.path, &request_line(), DEADLINE),
        unavailable(UnavailableReason::ClosedWithoutReply)
    );
}

#[test]
fn a_reply_over_the_cap_is_reply_over_cap_not_an_allocation() {
    let agent = agent(|mut stream| {
        let _ = stream.write_all(&vec![b'a'; MAX_PAYLOAD_BYTES + 16]);
        let _ = stream.write_all(b"\n");
    });
    assert_eq!(
        client::ask(&agent.path, &request_line(), Duration::from_secs(5)),
        unavailable(UnavailableReason::ReplyOverCap)
    );
}

#[test]
fn a_garbage_reply_is_reply_unparseable() {
    let agent = replying("hello, I am not JSON");
    assert_eq!(
        client::ask(&agent.path, &request_line(), DEADLINE),
        unavailable(UnavailableReason::ReplyUnparseable)
    );
}

#[test]
fn an_unknown_status_is_reply_unparseable_never_a_guess() {
    let agent = replying(r#"{"status":"partial","schema_version":1,"slots":{}}"#);
    assert_eq!(
        client::ask(&agent.path, &request_line(), DEADLINE),
        unavailable(UnavailableReason::ReplyUnparseable)
    );
}

/* ── admission ────────────────────────────────────────────────────────────── */

const MODIFIED_SOURCE: &str = "diff --git a/src/lib.rs b/src/lib.rs\n\
index 1111111..2222222 100644\n\
--- a/src/lib.rs\n\
+++ b/src/lib.rs\n\
@@ -1 +1 @@\n\
-fn a() {}\n\
+fn a() { b() }\n";

const ADDED_DOC: &str = "diff --git a/README.md b/README.md\n\
new file mode 100644\n\
index 0000000..1111111\n\
--- /dev/null\n\
+++ b/README.md\n\
@@ -0,0 +1 @@\n\
+# hello\n";

fn subjects(conventional: bool) -> Vec<String> {
    if conventional {
        vec!["feat: add a".into(), "fix: mend b".into(), "docs: c".into()]
    } else {
        vec!["Add a".into(), "Mend b".into(), "Write c".into()]
    }
}

fn low_confidence(conventional: bool) -> CommitDraft {
    let draft = commit_brief::draft_change(
        MODIFIED_SOURCE,
        None,
        None,
        &subjects(conventional),
        "main",
        false,
    );
    assert!(!draft.high_confidence && draft.change_type.is_none() && draft.prefix.is_none());
    draft
}

/// Consult with asking on and no store, against an agent that replies `reply`.
fn consult_with(reply: &'static str, draft: &mut CommitDraft) -> super::Consulted {
    let agent = replying(reply);
    let pending = Mutex::new(Pending::new());
    let ctx = Consult {
        ask: true,
        socket: Some(&agent.path),
        deadline: DEADLINE,
        store: None,
        pending: &pending,
    };
    consult(&ctx, "/repo", MODIFIED_SOURCE.as_bytes(), draft)
}

#[test]
fn a_known_answer_pre_selects_the_missing_type_and_nothing_else() {
    let before = low_confidence(true);
    let mut draft = before.clone();
    let consulted = consult_with(ANSWER_FIX, &mut draft);
    assert_eq!(consulted.prefilled, Some("fix"));
    assert!(draft.subject.starts_with("fix"), "{}", draft.subject);
    assert!(draft.message.starts_with(&draft.subject));
    assert!(draft.brief.contains("Keep this prefix exactly: fix"));
    assert!(
        !draft.high_confidence,
        "a suggestion is not the classifier's certainty"
    );
    assert_eq!(
        draft.change_type, None,
        "the classifier's own choice is untouched"
    );
    assert_eq!(draft.body, before.body);
    assert_eq!(draft.facts, before.facts);
}

#[test]
fn an_answer_outside_the_known_types_changes_nothing() {
    let before = low_confidence(true);
    let mut draft = before.clone();
    let consulted = consult_with(ANSWER_WIP, &mut draft);
    // Not one of the options that were asked about, so not an answer at all.
    assert_eq!(
        consulted.outcome,
        unavailable(UnavailableReason::ReplyUnparseable)
    );
    assert_eq!(consulted.prefilled, None);
    assert_eq!(draft, before);
}

#[test]
fn an_answer_cannot_replace_a_type_the_classifier_already_chose() {
    let before = commit_brief::draft_change(ADDED_DOC, None, None, &subjects(true), "main", false);
    assert!(before.high_confidence && before.change_type.is_some());
    let mut draft = before.clone();
    let consulted = consult_with(ANSWER_FIX, &mut draft);
    assert_eq!(consulted.prefilled, None);
    assert_eq!(draft, before);
    // And the guard holds below the consult gate too.
    let mut direct = before.clone();
    assert!(!commit_brief::prefill_type(&mut direct, "fix"));
    assert_eq!(direct, before);
}

#[test]
fn an_answer_never_writes_a_prefix_into_a_non_conventional_repository() {
    let before = low_confidence(false);
    let mut draft = before.clone();
    assert_eq!(consult_with(ANSWER_FIX, &mut draft).prefilled, None);
    assert_eq!(draft, before);
}

#[test]
fn abstentions_refusals_and_errors_leave_the_draft_byte_for_byte() {
    for reply in [ANSWER_NOUL, ANSWER_DEGRADED, REFUSED, ERROR, "garbage"] {
        let before = low_confidence(true);
        let mut draft = before.clone();
        let consulted = consult_with(reply, &mut draft);
        assert_eq!(consulted.prefilled, None, "{reply}");
        assert_eq!(draft, before, "{reply}");
    }
}

#[test]
fn asking_off_sends_nothing_and_changes_nothing() {
    let agent = replying(ANSWER_FIX);
    let pending = Mutex::new(Pending::new());
    let ctx = Consult {
        ask: false,
        socket: Some(&agent.path),
        deadline: DEADLINE,
        store: None,
        pending: &pending,
    };
    let before = low_confidence(true);
    let mut draft = before.clone();
    let consulted = consult(&ctx, "/repo", MODIFIED_SOURCE.as_bytes(), &mut draft);
    assert_eq!(
        consulted.outcome,
        Outcome::NotAsked {
            reason: NotAskedReason::Disabled
        }
    );
    assert_eq!(draft, before);
    assert!(
        agent
            .requests
            .recv_timeout(Duration::from_millis(200))
            .is_err(),
        "no connection was made"
    );
}

#[test]
fn a_cut_patch_is_not_asked() {
    let agent = replying(ANSWER_FIX);
    let pending = Mutex::new(Pending::new());
    let ctx = Consult {
        ask: true,
        socket: Some(&agent.path),
        deadline: DEADLINE,
        store: None,
        pending: &pending,
    };
    let mut draft =
        commit_brief::draft_change(MODIFIED_SOURCE, None, None, &subjects(true), "main", true);
    let before = draft.clone();
    let consulted = consult(&ctx, "/repo", MODIFIED_SOURCE.as_bytes(), &mut draft);
    assert_eq!(
        consulted.outcome,
        Outcome::NotAsked {
            reason: NotAskedReason::PatchTruncated
        }
    );
    assert_eq!(draft, before);
}

/* ── the writer ───────────────────────────────────────────────────────────── */

fn held_out_store() -> (tempfile::TempDir, Store) {
    let root = tempfile::tempdir().expect("temp dir");
    let dir = root.path().join("Lappi/heldout/caller-records/gitpulse");
    (root, Store::new(dir).expect("held-out store"))
}

const DAY: &str = "2026-10-06";

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path)
        .expect("metadata")
        .permissions()
        .mode()
        & 0o777
}

#[test]
fn records_are_append_only_0600_in_0700_directories() {
    let _env = crate::test_support::env::env_serial();
    let (root, store) = held_out_store();
    assert_eq!(
        store.append(DAY, b"{\"n\":1}").expect("append"),
        Appended::Written
    );
    let file = store.dir().join(format!("{DAY}.jsonl"));
    let first = std::fs::read(&file).expect("read");
    assert_eq!(
        store.append(DAY, b"{\"n\":2}").expect("append"),
        Appended::Written
    );
    let both = std::fs::read(&file).expect("read");
    assert!(
        both.starts_with(&first),
        "an append never rewrites what is there"
    );
    assert_eq!(both, b"{\"n\":1}\n{\"n\":2}\n");
    assert_eq!(mode(&file), 0o600);
    for dir in [
        store.dir().to_path_buf(),
        root.path().join("Lappi/heldout/caller-records"),
        root.path().join("Lappi/heldout"),
        root.path().join("Lappi"),
    ] {
        assert_eq!(mode(&dir), 0o700, "{}", dir.display());
    }
    assert_eq!(store.status().written, 2);
}

#[test]
fn a_loose_existing_file_is_tightened_to_0600() {
    let _env = crate::test_support::env::env_serial();
    let (_root, store) = held_out_store();
    std::fs::create_dir_all(store.dir()).expect("mkdir");
    let file = store.dir().join(format!("{DAY}.jsonl"));
    std::fs::write(&file, b"").expect("create");
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o644)).expect("chmod");
    store.append(DAY, b"{}").expect("append");
    assert_eq!(mode(&file), 0o600);
}

#[test]
fn a_line_over_64_kib_is_dropped_and_counted() {
    let _env = crate::test_support::env::env_serial();
    let (_root, store) = held_out_store();
    let line = vec![b'a'; record::MAX_RECORD_BYTES + 1];
    assert_eq!(
        store.append(DAY, &line).expect("append"),
        Appended::Dropped("line_over_cap")
    );
    assert_eq!(
        store.append(DAY, b"a\nb").expect("append"),
        Appended::Dropped("line_over_cap")
    );
    let exact = vec![b'a'; record::MAX_RECORD_BYTES];
    assert_eq!(
        store.append(DAY, &exact).expect("append"),
        Appended::Written
    );
    let status = store.status();
    assert_eq!(
        (status.written, status.dropped, status.stopped),
        (1, 2, None)
    );
}

#[test]
fn a_full_day_file_stops_recording_and_counts_every_drop() {
    let _env = crate::test_support::env::env_serial();
    let (_root, store) = held_out_store();
    std::fs::create_dir_all(store.dir()).expect("mkdir");
    let file = store.dir().join(format!("{DAY}.jsonl"));
    // Sparse: the length is what the cap reads, not the blocks.
    let handle = std::fs::File::create(&file).expect("create");
    handle
        .set_len(record::MAX_DAY_FILE_BYTES - 4)
        .expect("set_len");
    drop(handle);
    assert_eq!(
        store.append(DAY, b"{\"n\":1}").expect("append"),
        Appended::Dropped("day_file_over_cap")
    );
    assert_eq!(
        store.append("2026-10-07", b"{}").expect("append"),
        Appended::Dropped("stopped")
    );
    let status = store.status();
    assert_eq!(status.stopped.as_deref(), Some("day_file_over_cap"));
    assert_eq!((status.written, status.dropped), (0, 2));
    assert_eq!(
        std::fs::metadata(&file).expect("metadata").len(),
        record::MAX_DAY_FILE_BYTES - 4,
        "nothing was appended past the cap"
    );
}

#[test]
fn a_full_store_stops_recording() {
    let _env = crate::test_support::env::env_serial();
    let (_root, store) = held_out_store();
    std::fs::create_dir_all(store.dir()).expect("mkdir");
    for (i, day) in ["2026-01-01", "2026-01-02", "2026-01-03", "2026-01-04"]
        .iter()
        .enumerate()
    {
        let handle =
            std::fs::File::create(store.dir().join(format!("{day}.jsonl"))).expect("create");
        let len = if i == 3 {
            record::MAX_STORE_BYTES - 3 * (record::MAX_STORE_BYTES / 4)
        } else {
            record::MAX_STORE_BYTES / 4
        };
        handle.set_len(len).expect("set_len");
    }
    assert_eq!(
        store.append(DAY, b"{}").expect("append"),
        Appended::Dropped("store_over_cap")
    );
    assert_eq!(store.status().stopped.as_deref(), Some("store_over_cap"));
    assert!(!store.dir().join(format!("{DAY}.jsonl")).exists());
}

#[test]
fn lappi_collect_zero_forces_recording_off() {
    let serial = crate::test_support::env::env_serial();
    let (_root, store) = held_out_store();
    {
        let _off = crate::test_support::env::bind_env(&serial).set(record::COLLECT_ENV, "0");
        assert_eq!(
            store.append(DAY, b"{}").expect("append"),
            Appended::ForcedOff
        );
        assert!(!store.dir().exists(), "nothing was created");
        assert_eq!(store.status().dropped, 0, "forced off is not a drop");
    }
    let _on = crate::test_support::env::bind_env(&serial).set(record::COLLECT_ENV, "1");
    assert_eq!(store.append(DAY, b"{}").expect("append"), Appended::Written);
}

#[test]
fn concurrent_writers_produce_only_whole_lines() {
    let _env = crate::test_support::env::env_serial();
    let root = tempfile::tempdir().expect("temp dir");
    let dir = root.path().join("heldout/caller-records/gitpulse");
    const WRITERS: usize = 8;
    const LINES: usize = 40;
    // Separate stores, so nothing in-process serialises them: only O_APPEND
    // and one write per line keep the lines whole.
    let handles: Vec<_> = (0..WRITERS)
        .map(|writer| {
            let dir = dir.clone();
            thread::spawn(move || {
                let store = Store::new(dir).expect("store");
                for line in 0..LINES {
                    let body = format!(
                        "{{\"writer\":{writer},\"line\":{line},\"pad\":\"{}\"}}",
                        "p".repeat(4096)
                    );
                    assert_eq!(
                        store.append(DAY, body.as_bytes()).expect("append"),
                        Appended::Written
                    );
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("writer thread");
    }
    let text = std::fs::read_to_string(dir.join(format!("{DAY}.jsonl"))).expect("read");
    assert!(text.ends_with('\n'));
    let mut seen = BTreeSet::new();
    for line in text.lines() {
        let value: Value = serde_json::from_str(line).expect("every line is whole JSON");
        seen.insert((value["writer"].as_u64(), value["line"].as_u64()));
    }
    assert_eq!(seen.len(), WRITERS * LINES);
}

/* ── records ──────────────────────────────────────────────────────────────── */

const DECISION_KEYS: [&str; 13] = [
    "record",
    "record_version",
    "kind",
    "record_id",
    "app",
    "app_version",
    "decision_point",
    "created_at",
    "admission",
    "facts",
    "app_choice",
    "lappi",
    "redaction",
];
const OUTCOME_KEYS: [&str; 11] = [
    "record",
    "record_version",
    "kind",
    "record_id",
    "app",
    "app_version",
    "decision_point",
    "created_at",
    "admission",
    "observed",
    "redaction",
];
const LAPPI_KEYS: [&str; 7] = [
    "asked",
    "task",
    "reading",
    "kind",
    "backend",
    "slots",
    "latency_ms",
];

fn keys(value: &Value) -> BTreeSet<String> {
    value
        .as_object()
        .expect("an object")
        .keys()
        .cloned()
        .collect()
}

fn set(names: &[&str]) -> BTreeSet<String> {
    names.iter().map(|name| (*name).to_string()).collect()
}

/// The contract's shape and `lappi` consistency rules, asserted on one line.
/// The checker binary is the authority; this keeps the suite honest without it.
fn assert_record_shape(line: &[u8]) -> Value {
    assert!(line.len() <= record::MAX_RECORD_BYTES);
    let value: Value = serde_json::from_slice(line).expect("a JSON line");
    assert_eq!(value["record"], "lappi.caller_record");
    assert_eq!(value["record_version"], 1);
    assert_eq!(value["admission"], "not_admitted");
    assert_eq!(value["app"], "gitpulse");
    assert_eq!(value["decision_point"], "gitpulse.commit_type");
    assert_eq!(value["redaction"]["policy"], "gitpulse.ledger.redact");
    assert!(value["redaction"]["fields_redacted"].is_u64());
    assert_eq!(
        keys(&value["redaction"]),
        set(&["policy", "fields_redacted"])
    );
    let created = value["created_at"].as_str().expect("created_at");
    assert!(
        created.ends_with('Z') && created.as_bytes()[10] == b'T',
        "{created}"
    );
    let id = value["record_id"].as_str().expect("record_id");
    assert!(
        id.len() == 32
            && id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    );
    match value["kind"].as_str() {
        Some("decision") => {
            assert_eq!(keys(&value), set(&DECISION_KEYS));
            let lappi = &value["lappi"];
            assert_eq!(keys(lappi), set(&LAPPI_KEYS));
            let reading = lappi["reading"].as_str().expect("reading");
            let asked = lappi["asked"].as_bool().expect("asked");
            assert_eq!(asked, reading != "not_asked");
            assert_eq!(asked, lappi["task"].is_string());
            match reading {
                "model_answered" | "model_abstained" => {
                    assert!(lappi["slots"].is_object() && lappi["backend"].is_string());
                    assert!(lappi["kind"].is_null());
                }
                "request_refused" | "backend_failed" | "unavailable" => {
                    assert!(lappi["kind"].is_string() && lappi["slots"].is_null());
                    assert!(lappi["backend"].is_null());
                }
                "not_asked" => {
                    for key in ["kind", "backend", "slots", "latency_ms"] {
                        assert!(lappi[key].is_null(), "{key}");
                    }
                }
                other => panic!("unknown reading {other}"),
            }
        }
        Some("outcome") => assert_eq!(keys(&value), set(&OUTCOME_KEYS)),
        other => panic!("unknown kind {other:?}"),
    }
    value
}

fn decision_for(outcome: &Outcome, id: &str) -> Vec<u8> {
    let draft = low_confidence(true);
    record::decision_line(&record::DecisionInput {
        record_id: id,
        created_at: "2026-10-06T15:04:05.123Z",
        draft: &draft,
        prefilled: None,
        outcome,
        latency_ms: Some(3),
    })
    .expect("a decision line")
}

fn every_outcome() -> Vec<Outcome> {
    vec![
        client::parse_reply(ANSWER_FIX.as_bytes()),
        client::parse_reply(ANSWER_NOUL.as_bytes()),
        client::parse_reply(ANSWER_DEGRADED.as_bytes()),
        client::parse_reply(REFUSED.as_bytes()),
        client::parse_reply(ERROR.as_bytes()),
        unavailable(UnavailableReason::Deadline),
        Outcome::NotAsked {
            reason: NotAskedReason::Disabled,
        },
    ]
}

#[test]
fn decision_records_have_the_contract_shape_for_every_outcome() {
    for outcome in every_outcome() {
        let value = assert_record_shape(&decision_for(&outcome, ID));
        assert_eq!(value["lappi"]["reading"], outcome.reading());
        // Structure, not content: nothing of the patch is in the facts.
        let text = value.to_string();
        assert!(
            !text.contains("src/lib.rs") && !text.contains("fn a()"),
            "{text}"
        );
        assert_eq!(value["facts"]["roles"]["source"], 1);
        assert_eq!(value["facts"]["kinds"]["modified"], 1);
        assert_eq!(value["app_choice"]["type"], Value::Null);
        assert_eq!(value["app_choice"]["high_confidence"], false);
    }
}

#[test]
fn outcome_records_carry_the_parsed_subject_never_the_message() {
    let line = record::outcome_line(
        ID,
        "2026-10-06T15:06:00.250Z",
        "fix(engine)!: stop leaking the secret plan\n\nlong body text",
    )
    .expect("an outcome line");
    let value = assert_record_shape(&line);
    assert_eq!(value["observed"]["type"], "fix");
    assert_eq!(value["observed"]["scope"], "engine");
    assert_eq!(value["observed"]["breaking"], true);
    assert_eq!(value["observed"]["committed"], true);
    let text = value.to_string();
    assert!(
        !text.contains("secret plan") && !text.contains("long body"),
        "{text}"
    );

    let plain = assert_record_shape(
        &record::outcome_line(ID, "2026-10-06T15:06:00.250Z", "Make it work").expect("line"),
    );
    assert_eq!(plain["observed"]["type"], Value::Null);
    assert_eq!(plain["observed"]["conventional"], false);
}

#[test]
fn a_credential_in_a_reply_is_redacted_before_it_is_written() {
    let token = "ghp_0123456789abcdefghijklmnopqrstuvwxyzA";
    let reply = format!(
        r#"{{"status":"ok","schema_version":1,"backend":"{token}","degraded":false,"slots":{{"commit_type":{{"value":"fix","conformal_set":null,"score":0.5,"noul":false,"degraded":false}}}}}}"#
    );
    let outcome = client::parse_reply(reply.as_bytes());
    let line = decision_for(&outcome, ID);
    let text = String::from_utf8(line.clone()).expect("UTF-8");
    assert!(!text.contains(token), "{text}");
    let value = assert_record_shape(&line);
    assert!(value["redaction"]["fields_redacted"].as_u64() >= Some(1));
}

#[test]
fn a_decision_and_its_commit_pair_through_the_pending_map() {
    let _env = crate::test_support::env::env_serial();
    let (_root, store) = held_out_store();
    let agent = replying(REFUSED);
    let pending = Mutex::new(Pending::new());
    let repo = tempfile::tempdir().expect("repo dir");
    let repo_path = repo.path().to_string_lossy().to_string();
    let ctx = Consult {
        ask: true,
        socket: Some(&agent.path),
        deadline: DEADLINE,
        store: Some(&store),
        pending: &pending,
    };
    let mut draft = low_confidence(true);
    let consulted = consult(&ctx, &repo_path, MODIFIED_SOURCE.as_bytes(), &mut draft);
    assert_eq!(consulted.recorded, Some(Appended::Written));
    assert_eq!(consulted.outcome.reading(), "request_refused");

    let observed = observe_commit(Some(&store), &pending, &repo_path, "refactor: split it");
    assert_eq!(observed, Some(Appended::Written));
    assert_eq!(
        observe_commit(Some(&store), &pending, &repo_path, "fix: again"),
        None,
        "a decision pairs with at most one outcome"
    );

    let lines = read_store(&store);
    assert_eq!(lines.len(), 2);
    let decision = assert_record_shape(lines[0].as_bytes());
    let outcome = assert_record_shape(lines[1].as_bytes());
    assert_eq!(decision["record_id"], outcome["record_id"]);
    assert_eq!(decision["lappi"]["kind"], "task_not_trained");
    assert_eq!(outcome["observed"]["type"], "refactor");
}

#[test]
fn recording_off_writes_nothing_even_when_asking() {
    let agent = replying(REFUSED);
    let pending = Mutex::new(Pending::new());
    let ctx = Consult {
        ask: true,
        socket: Some(&agent.path),
        deadline: DEADLINE,
        store: None,
        pending: &pending,
    };
    let mut draft = low_confidence(true);
    let consulted = consult(&ctx, "/repo", MODIFIED_SOURCE.as_bytes(), &mut draft);
    assert_eq!(consulted.recorded, None);
    assert!(pending.lock().expect("pending").is_empty());
}

/* ── both switches off: no lookup, no connect, no write ───────────────────── */

fn switches(ask: bool, record: bool) -> crate::tool_config::LappiSettings {
    crate::tool_config::LappiSettings {
        ask_on_ambiguous_commit_type: ask,
        ask_on_pr_triage: false,
        record_caller_data: record,
        ..Default::default()
    }
}

/// Pins the claim at `lappi/mod.rs` on `consult_on_commit_type`: with nothing
/// allowed it returns before any socket or store I/O. The transport is
/// resolved by a closure that panics, so a consultation that got past the gate
/// would fail here rather than quietly find nothing to connect to. A connect
/// to a missing socket and an append to an unset store both fail soft, which
/// is why asserting on their outcomes proves nothing.
#[test]
fn with_nothing_allowed_a_consultation_looks_up_no_socket_and_no_store() {
    let pending = Mutex::new(Pending::new());
    let before = low_confidence(true);
    // Both off; and recording switched on but forced off by `LAPPI_COLLECT=0`
    // with asking off, which is the same nothing.
    for (settings, forced_off) in [
        (switches(false, false), false),
        (switches(false, false), true),
        (switches(false, true), true),
    ] {
        let mut draft = before.clone();
        let consulted = consult_gated(
            &settings,
            forced_off,
            |_| panic!("nothing is allowed, yet the socket and the store were looked up"),
            &pending,
            "/repo",
            MODIFIED_SOURCE.as_bytes(),
            &mut draft,
        );
        assert_eq!(consulted, None, "{settings:?} forced_off={forced_off}");
        assert_eq!(draft, before, "the draft is untouched");
        assert!(pending.lock().expect("pending").is_empty());
    }
}

/// The control for the test above: each switch that is on does resolve what it
/// needs, once, and is told whether recording is allowed. Without this the
/// panic test could pass because nothing ever reaches the closure.
#[test]
fn an_allowed_switch_resolves_its_transport_once() {
    let agent = replying(REFUSED);
    let (_root, store) = held_out_store();
    let pending = Mutex::new(Pending::new());

    let asked_with = std::cell::Cell::new(None);
    let consulted = consult_gated(
        &switches(true, false),
        false,
        |recording| {
            assert!(
                asked_with.replace(Some(recording)).is_none(),
                "resolved twice"
            );
            Transport {
                socket: Some(agent.path.clone()),
                store: None,
            }
        },
        &pending,
        "/repo",
        MODIFIED_SOURCE.as_bytes(),
        &mut low_confidence(true),
    )
    .expect("asking is allowed");
    assert_eq!(
        asked_with.get(),
        Some(false),
        "asking alone does not record"
    );
    assert_eq!(consulted.outcome.reading(), "request_refused");
    assert_eq!(consulted.recorded, None);

    let asked_with = std::cell::Cell::new(None);
    let consulted = consult_gated(
        &switches(false, true),
        false,
        |recording| {
            assert!(
                asked_with.replace(Some(recording)).is_none(),
                "resolved twice"
            );
            Transport {
                socket: None,
                store: Some(&store),
            }
        },
        &pending,
        "/repo",
        MODIFIED_SOURCE.as_bytes(),
        &mut low_confidence(true),
    )
    .expect("recording is allowed");
    assert_eq!(asked_with.get(), Some(true));
    assert_eq!(consulted.recorded, Some(Appended::Written));

    // `LAPPI_COLLECT=0` turns recording off whatever the switch says, while
    // asking, which it does not govern, still goes ahead.
    let asked_with = std::cell::Cell::new(None);
    let consulted = consult_gated(
        &switches(true, true),
        true,
        |recording| {
            asked_with.set(Some(recording));
            Transport {
                socket: Some(agent.path.clone()),
                store: None,
            }
        },
        &pending,
        "/repo",
        MODIFIED_SOURCE.as_bytes(),
        &mut low_confidence(true),
    );
    assert!(consulted.is_some());
    assert_eq!(asked_with.get(), Some(false));
}

/// The commit side of the same claim: with recording off the store is not
/// looked up, and a pending decision is still consumed so a later opt-in
/// cannot pair a commit with a stale draft.
#[test]
fn with_recording_off_a_commit_outcome_looks_up_no_store() {
    let (_root, store) = held_out_store();
    let agent = replying(REFUSED);
    let pending = Mutex::new(Pending::new());
    let repo = tempfile::tempdir().expect("repo dir");
    let repo_path = repo.path().to_string_lossy().to_string();
    let ctx = Consult {
        ask: true,
        socket: Some(&agent.path),
        deadline: DEADLINE,
        store: Some(&store),
        pending: &pending,
    };
    consult(
        &ctx,
        &repo_path,
        MODIFIED_SOURCE.as_bytes(),
        &mut low_confidence(true),
    );
    assert!(!pending.lock().expect("pending").is_empty());
    let before = read_store(&store);

    for (settings, forced_off) in [
        (switches(false, false), false),
        (switches(true, false), false),
        (switches(false, true), true),
    ] {
        let written = record_outcome_gated(
            &settings,
            forced_off,
            || panic!("recording is off, yet the store was looked up"),
            &pending,
            &repo_path,
            "fix: mend it",
        );
        assert_eq!(written, None, "{settings:?} forced_off={forced_off}");
        assert_eq!(read_store(&store), before, "nothing was written");
    }
    assert!(
        pending.lock().expect("pending").is_empty(),
        "the decision is consumed, not left to pair with a later commit"
    );

    consult(
        &ctx,
        &repo_path,
        MODIFIED_SOURCE.as_bytes(),
        &mut low_confidence(true),
    );
    let calls = std::cell::Cell::new(0);
    let written = record_outcome_gated(
        &switches(false, true),
        false,
        || {
            calls.set(calls.get() + 1);
            Some(&store)
        },
        &pending,
        &repo_path,
        "fix: mend it",
    );
    assert_eq!(written, Some(Appended::Written));
    assert_eq!(calls.get(), 1);
}

/* ── the public entry points, with the real settings, environment and paths ── */

/// `$HOME`, the tool config and the agent socket all point into temp
/// directories, so the public wrappers read real settings and resolve real
/// paths without touching the user's.
struct Entry {
    home: tempfile::TempDir,
    _config: tempfile::TempDir,
    _sock_dir: tempfile::TempDir,
    listener: UnixListener,
}

/// The fixture and the environment binding that points the process at it. The
/// binding owns the environment lock and is dropped (restoring the variables)
/// before the directories are.
fn entry_world() -> (Entry, crate::test_support::env::EnvBinding<'static>) {
    let serial = crate::test_support::env::env_serial();
    let home = tempfile::tempdir_in("/tmp").expect("home");
    let config = tempfile::tempdir_in("/tmp").expect("config dir");
    let sock_dir = socket_dir();
    let sock = sock_dir.path().join("qd.sock");
    let listener = UnixListener::bind(&sock).expect("a listener that is never meant to be reached");
    listener.set_nonblocking(true).expect("nonblocking");
    let env = crate::test_support::env::bind_env_owned(serial)
        .set("HOME", home.path())
        .set(client::SOCKET_ENV, &sock)
        .set(
            crate::tool_config::TOOL_CONFIG_ENV,
            config.path().join("tools.json"),
        )
        .remove(record::COLLECT_ENV)
        .invalidating(crate::tool_config::invalidate_cache);
    let world = Entry {
        home,
        _config: config,
        _sock_dir: sock_dir,
        listener,
    };
    (world, env)
}

impl Entry {
    /// Whether anything connected to the listener. The kernel queues a
    /// connection when `connect(2)` returns, so after the call under test has
    /// returned this is exact, not a race.
    fn was_connected(&self) -> bool {
        self.listener.accept().is_ok()
    }

    /// Whether the caller-record store directory exists under the temp `$HOME`.
    fn store_created(&self) -> bool {
        self.home
            .path()
            .join(record::STORE_RELATIVE_TO_HOME)
            .exists()
    }
}

fn save_switches(ask: bool, record_data: bool) {
    crate::tool_config::set_lappi_settings(switches(ask, record_data)).expect("save settings");
    crate::tool_config::invalidate_cache();
}

/// With both switches off, `consult_on_commit_type` and `record_commit_outcome`
/// connect to nothing and create no store, driven through the real settings
/// reader and path lookups. (Removing `consult_gated`'s early return alone is
/// not visible here: with both off nothing would be asked or recorded anyway.
/// That return is pinned by the resolver tests above; this pins the outcome
/// the return exists for, against a wrapper that passes the wrong inputs.)
#[test]
fn the_public_entry_points_with_both_switches_off_touch_no_socket_and_no_store() {
    let (world, _env) = entry_world();
    assert_eq!(
        crate::tool_config::lappi_settings(),
        crate::tool_config::LappiSettings::default()
    );
    let before = low_confidence(true);
    let mut draft = before.clone();
    super::consult_on_commit_type("/repo", MODIFIED_SOURCE.as_bytes(), &mut draft);
    super::record_commit_outcome("/repo", "fix: mend it");
    assert!(
        !world.was_connected(),
        "a connection was made with both off"
    );
    assert!(!world.store_created(), "a store was created with both off");
    assert_eq!(draft, before, "the draft is untouched");
}

/// `LAPPI_COLLECT=0` forces recording off whatever the switch says. A wrapper
/// that stopped passing it on would create the store here.
#[test]
fn collect_zero_keeps_the_public_entry_points_off_the_store_and_the_socket() {
    let (world, env) = entry_world();
    let _env = env.set(record::COLLECT_ENV, "0");
    save_switches(false, true);
    let mut draft = low_confidence(true);
    super::consult_on_commit_type("/repo", MODIFIED_SOURCE.as_bytes(), &mut draft);
    super::record_commit_outcome("/repo", "fix: mend it");
    assert!(!world.was_connected());
    assert!(!world.store_created(), "recording was forced off");
}

/// Control: asking alone does connect, and still creates no store, so the
/// negatives above are not vacuous and asking is not what opens the store.
///
/// Order-dependent by construction: `default_store()` is a process-wide
/// `OnceLock`, so this test catches the "store opened even when recording is
/// off" mutant only when it is the first test in the process to reach it. A
/// run that filters to this test alone always does; a full run may not. The
/// gate itself is pinned by the resolver tests above, which do not depend on
/// order.
#[test]
fn asking_alone_connects_through_the_public_entry_point_and_creates_no_store() {
    let (world, env) = entry_world();
    let agent = replying(REFUSED);
    let _env = env.set(client::SOCKET_ENV, &agent.path);
    save_switches(true, false);
    let mut draft = low_confidence(true);
    super::consult_on_commit_type("/repo", MODIFIED_SOURCE.as_bytes(), &mut draft);
    super::record_commit_outcome("/repo", "fix: mend it");
    assert!(
        agent.requests.recv_timeout(DEADLINE).is_ok(),
        "asking is on, so the agent must have been asked"
    );
    assert!(!world.was_connected(), "only the agent under test was used");
    assert!(!world.store_created(), "recording is off: no store");
}

fn read_store(store: &Store) -> Vec<String> {
    let mut lines = Vec::new();
    let mut files: Vec<_> = std::fs::read_dir(store.dir())
        .expect("store dir")
        .map(|entry| entry.expect("entry").path())
        .filter(|path| path.extension().is_some_and(|ext| ext == "jsonl"))
        .collect();
    files.sort();
    for file in files {
        let text = std::fs::read_to_string(file).expect("read");
        lines.extend(text.lines().map(str::to_string));
    }
    lines
}

#[test]
fn the_shapes_match_the_contract_fixture_when_it_is_present() {
    let Some(root) = std::env::var_os("LAPPI_DECISION_DIR") else {
        eprintln!("fixture key-set check NOT RUN: LAPPI_DECISION_DIR is unset");
        return;
    };
    let fixture = Path::new(&root).join("fixtures/caller/valid-records.jsonl");
    let text = std::fs::read_to_string(&fixture)
        .unwrap_or_else(|error| panic!("{} unreadable: {error}", fixture.display()));
    let ours_decision: Value =
        serde_json::from_slice(&decision_for(&every_outcome()[3], ID)).expect("JSON");
    let ours_outcome: Value = serde_json::from_slice(
        &record::outcome_line(ID, "2026-10-06T15:06:00.250Z", "fix(engine): x").expect("line"),
    )
    .expect("JSON");
    let mut matched = 0;
    for line in text
        .lines()
        .filter(|line| line.contains("\"app\":\"gitpulse\""))
    {
        let theirs: Value = serde_json::from_str(line).expect("fixture JSON");
        let ours = if theirs["kind"] == "decision" {
            &ours_decision
        } else {
            &ours_outcome
        };
        assert_eq!(keys(ours), keys(&theirs), "top-level keys");
        assert_eq!(keys(&ours["redaction"]), keys(&theirs["redaction"]));
        if theirs["kind"] == "decision" {
            assert_eq!(keys(&ours["lappi"]), keys(&theirs["lappi"]));
            for key in keys(&theirs["facts"]) {
                assert!(ours["facts"].get(&key).is_some(), "facts.{key}");
            }
        }
        matched += 1;
    }
    assert_eq!(matched, 2, "the fixture's two gitpulse lines");
}

#[test]
fn records_pass_the_contract_checker_binary_when_it_is_available() {
    let _env = crate::test_support::env::env_serial();
    let (_root, store) = held_out_store();
    let mut outcomes = every_outcome();
    // A reply carrying a credential: what the redactor leaves must still pass
    // the checker's own secret screen.
    outcomes.push(client::parse_reply(
        br#"{"status":"ok","schema_version":1,"backend":"ghp_0123456789abcdefghijklmnopqrstuvwxyzA","degraded":false,"slots":{"commit_type":{"value":"fix","conformal_set":null,"score":0.5,"noul":false,"degraded":false}}}"#,
    ));
    for (i, outcome) in outcomes.iter().enumerate() {
        let id = format!("{i:032x}");
        let line = decision_for(outcome, &id);
        assert_eq!(store.append(DAY, &line).expect("append"), Appended::Written);
        let outcome_line =
            record::outcome_line(&id, "2026-10-06T15:06:00.250Z", "feat(ui)!: x").expect("line");
        assert_eq!(
            store.append(DAY, &outcome_line).expect("append"),
            Appended::Written
        );
    }
    let file = store.dir().join(format!("{DAY}.jsonl"));
    for line in read_store(&store) {
        assert_record_shape(line.as_bytes());
    }

    let Some(bin) = std::env::var_os("QD_CALLER_RECORDS_BIN") else {
        eprintln!(
            "cross-check NOT RUN: QD_CALLER_RECORDS_BIN is unset, so {} was not checked by \
             qd-caller-records",
            file.display()
        );
        return;
    };
    use crate::procguard::LockedSpawn as _;
    let output = std::process::Command::new(&bin)
        .arg(&file)
        .output_locked()
        .unwrap_or_else(|error| panic!("{} did not run: {error}", Path::new(&bin).display()));
    let report = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success(),
        "qd-caller-records refused the records ({}):\n{report}\n{}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );
    let report: Value = serde_json::from_str(report.trim()).expect("a JSON report");
    eprintln!("cross-check RUN: {report}");
}

/* ── settings ─────────────────────────────────────────────────────────────── */

#[test]
fn both_switches_default_off_and_a_malformed_block_stays_off() {
    let serial = crate::test_support::env::env_serial();
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("tools.json");
    let _env = crate::test_support::env::bind_env(&serial)
        .set(crate::tool_config::TOOL_CONFIG_ENV, &path)
        .invalidating(crate::tool_config::invalidate_cache);
    crate::tool_config::invalidate_cache();

    let absent = crate::tool_config::lappi_settings();

    std::fs::write(
        &path,
        r#"{"version":1,"devmap":{"binary":"/opt/devmap"},"lappi":{"ask_on_ambiguous_commit_type":"yes"}}"#,
    )
    .expect("write config");
    crate::tool_config::invalidate_cache();
    let malformed = crate::tool_config::lappi_settings();
    let kept = crate::tool_config::load().map(|cfg| cfg.devmap.binary);

    crate::tool_config::set_lappi_settings(crate::tool_config::LappiSettings {
        ask_on_ambiguous_commit_type: true,
        ask_on_pr_triage: false,
        record_caller_data: false,
        ..Default::default()
    })
    .expect("save");
    crate::tool_config::invalidate_cache();
    let saved = crate::tool_config::lappi_settings();

    assert_eq!(absent, crate::tool_config::LappiSettings::default());
    assert!(
        !absent.ask_on_ambiguous_commit_type
            && !absent.ask_on_pr_triage
            && !absent.record_caller_data
    );
    assert_eq!(malformed, crate::tool_config::LappiSettings::default());
    assert_eq!(
        kept,
        Ok(Some("/opt/devmap".to_string())),
        "other settings survive"
    );
    assert!(
        saved.ask_on_ambiguous_commit_type && !saved.ask_on_pr_triage && !saved.record_caller_data
    );
}

/* ── PR triage contract & ProductionLappiBackend ──────────────────────────── */

const PR_TRIAGE_ANSWER_PASS: &str = r#"{"status":"ok","schema_version":1,"backend":"qd-metal/qwen3.5-2b-base/tessl","degraded":false,"slots":{"triage_decision":{"value":"pass","conformal_set":["pass"],"score":0.91,"noul":false,"degraded":false}}}"#;
const PR_TRIAGE_ANSWER_ESCALATE: &str = r#"{"status":"ok","schema_version":1,"backend":"qd-metal/qwen3.5-2b-base/tessl","degraded":false,"slots":{"triage_decision":{"value":"escalate","conformal_set":["escalate"],"score":0.84,"noul":false,"degraded":false}}}"#;
const PR_TRIAGE_ANSWER_UNKNOWN: &str = r#"{"status":"ok","schema_version":1,"backend":"qd-metal/qwen3.5-2b-base/tessl","degraded":false,"slots":{"triage_decision":{"value":"merge_now","conformal_set":["merge_now"],"score":0.9,"noul":false,"degraded":false}}}"#;
const PR_TRIAGE_REFUSED: &str = r#"{"status":"refused","schema_version":1,"refusal":{"kind":"task_not_trained","task":"pr.triage.v1","available":["code.defect_class"]},"message":"not trained"}"#;

#[test]
fn pr_triage_advisor_handles_answered_refused_unavailable_and_cap() {
    let ctx = br#"{"deterministic_risk":"medium","file_count":2}"#;

    // Disabled advisor never touches any socket.
    let disabled = super::pr_triage::consult_pr_triage_advisor(false, None, DEADLINE, ctx);
    assert!(!disabled.enabled);
    assert_eq!(disabled.status, "disabled");
    assert_eq!(disabled.advisory_label, None);

    // Missing socket degrades cleanly without error.
    let missing = super::pr_triage::consult_pr_triage_advisor(true, None, DEADLINE, ctx);
    assert!(missing.enabled);
    assert_eq!(missing.status, "unavailable");
    assert_eq!(missing.reason.as_deref(), Some("socket_not_found"));
    assert_eq!(missing.advisory_label, None);

    // `task_not_trained` refusal degrades cleanly without error.
    let refuser = replying(PR_TRIAGE_REFUSED);
    let refused =
        super::pr_triage::consult_pr_triage_advisor(true, Some(&refuser.path), DEADLINE, ctx);
    assert_eq!(refused.status, "refused");
    assert_eq!(refused.reason.as_deref(), Some("task_not_trained"));
    assert_eq!(refused.advisory_label, None);

    // Real model answer admits canonical `pass` decision and sends schema-version-1 framing.
    let answerer = replying(PR_TRIAGE_ANSWER_PASS);
    let answered =
        super::pr_triage::consult_pr_triage_advisor(true, Some(&answerer.path), DEADLINE, ctx);
    assert_eq!(answered.status, "answered");
    assert_eq!(answered.advisory_label.as_deref(), Some("pass"));
    assert_eq!(answered.reason, None);
    assert_eq!(
        answered.backend.as_deref(),
        Some("qd-metal/qwen3.5-2b-base/tessl")
    );
    let sent = answerer
        .requests
        .recv_timeout(DEADLINE)
        .expect("pr triage request captured");
    assert_eq!(sent.last(), Some(&b'\n'));
    let request: Value = serde_json::from_slice(&sent[..sent.len() - 1]).expect("valid JSON");
    assert_eq!(request["schema_version"], 1);
    assert_eq!(request["task"], super::request::PR_TRIAGE_TASK);

    // Unknown choice label fails closed as reply_unparseable.
    let unknown = replying(PR_TRIAGE_ANSWER_UNKNOWN);
    let rejected =
        super::pr_triage::consult_pr_triage_advisor(true, Some(&unknown.path), DEADLINE, ctx);
    assert_eq!(rejected.status, "unavailable");
    assert_eq!(rejected.reason.as_deref(), Some("reply_unparseable"));
    assert_eq!(rejected.advisory_label, None);

    // Payload over MAX_PAYLOAD_BYTES is not sent.
    let huge = vec![b'x'; MAX_PAYLOAD_BYTES];
    let capped = super::pr_triage::consult_pr_triage_advisor(true, None, DEADLINE, &huge);
    assert_eq!(capped.status, "not_asked");
    assert_eq!(capped.reason.as_deref(), Some("over_payload_cap"));
}

#[test]
fn pr_triage_returns_deterministic_local_diff_and_worktree_collisions_without_daemon() {
    let dir = tempfile::tempdir().expect("temp dir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo dir");

    use crate::procguard::LockedSpawn as _;
    let run = |cwd: &Path, args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(cwd)
            .args(args)
            .output_locked()
            .unwrap_or_else(|err| panic!("spawn git {args:?} failed: {err}"));
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    };
    run(&repo, &["init", "-b", "main"]);
    run(&repo, &["config", "user.email", "test@example.com"]);
    run(&repo, &["config", "user.name", "Test"]);
    run(&repo, &["config", "commit.gpgsign", "false"]);

    std::fs::write(repo.join("shared.rs"), "pub fn a() -> i32 { 1 }\n").expect("write shared.rs");
    run(&repo, &["add", "shared.rs"]);
    run(&repo, &["commit", "-m", "initial"]);

    // Create a feature branch with a committed change to shared.rs.
    run(&repo, &["checkout", "-b", "feat/triage"]);
    std::fs::write(
        repo.join("shared.rs"),
        "pub fn a() -> i32 { 2 }\npub fn b() -> i32 { 3 }\n",
    )
    .expect("update shared.rs");
    run(&repo, &["add", "shared.rs"]);
    run(&repo, &["commit", "-m", "feat: update shared"]);

    // Create a sibling worktree on main and dirty shared.rs in both worktrees to trigger collision.
    let sibling = dir.path().join("sibling");
    run(
        &repo,
        &["worktree", "add", sibling.to_str().expect("utf8"), "main"],
    );
    std::fs::write(repo.join("shared.rs"), "pub fn a() -> i32 { 20 }\n").expect("dirty main wt");
    std::fs::write(sibling.join("shared.rs"), "pub fn a() -> i32 { 30 }\n")
        .expect("dirty sibling wt");
    crate::test_support::trust_repo(&repo);
    crate::test_support::trust_repo(&sibling);

    let report = super::pr_triage::triage_pr_with_options(
        repo.to_str().expect("utf8"),
        &super::pr_triage::PrTriageRequest {
            pr_number: None,
            base_ref: Some("main"),
            head_ref: Some("feat/triage"),
            head_oid: None,
            paths: None,
        },
        true,
        None, // No qd daemon running.
        DEADLINE,
    )
    .expect("deterministic triage succeeds without qd");

    assert_eq!(report.diff.source, "branch_diff");
    assert_eq!(report.diff.file_count, 1);
    assert_eq!(report.diff.files[0].path, "shared.rs");
    assert_eq!(report.collisions.overlapping_pr_files, 1);
    assert_eq!(report.collisions.items[0].path, "shared.rs");
    assert_eq!(report.deterministic_risk, "high");
    assert_eq!(report.advisor.status, "unavailable");
    assert_eq!(report.advisor.reason.as_deref(), Some("socket_not_found"));
}

const PR_TRIAGE_ANSWER_DEGRADED: &str = r#"{"status":"ok","schema_version":1,"backend":"reference-deterministic-v1","degraded":true,"slots":{"triage_decision":{"value":"pass","conformal_set":["pass"],"score":0.99,"noul":false,"degraded":true}}}"#;

#[test]
fn pr_triage_advisor_reads_canonical_v1_escalate_and_fails_closed_on_degraded() {
    let ctx = br#"{"deterministic_risk":"high","file_count":4}"#;
    let answerer = replying(PR_TRIAGE_ANSWER_ESCALATE);
    let answered =
        super::pr_triage::consult_pr_triage_advisor(true, Some(&answerer.path), DEADLINE, ctx);
    assert_eq!(answered.status, "answered");
    assert_eq!(answered.advisory_label.as_deref(), Some("escalate"));
    assert_eq!(answered.reason.as_deref(), Some("model_escalated"));
    assert_eq!(answered.stack_conflict_label, None);
    assert_eq!(answered.reviewer_route_label, None);

    let sent = answerer
        .requests
        .recv_timeout(DEADLINE)
        .expect("pr.triage.v1 request captured");
    let request: Value = serde_json::from_slice(&sent[..sent.len() - 1]).expect("valid JSON");
    assert_eq!(request["task"], super::request::PR_TRIAGE_TASK);
    assert_eq!(request["slots"].as_array().map(Vec::len), Some(1));
    assert_eq!(
        request["slots"][0]["name"],
        super::request::PR_TRIAGE_DECISION_SLOT
    );

    // Degraded backend reply fails closed to abstained.
    let degraded_agent = replying(PR_TRIAGE_ANSWER_DEGRADED);
    let degraded = super::pr_triage::consult_pr_triage_advisor(
        true,
        Some(&degraded_agent.path),
        DEADLINE,
        ctx,
    );
    assert_eq!(degraded.status, "abstained");
    assert_eq!(degraded.advisory_label, None);
    assert_eq!(degraded.stack_conflict_label, None);
    assert_eq!(degraded.reviewer_route_label, None);
}

#[test]
fn pr_triage_resolves_local_pr_refs_head_oid_stack_conflicts_and_unknown_empty_diff() {
    let dir = tempfile::tempdir().expect("temp dir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo dir");

    use crate::procguard::LockedSpawn as _;
    let run = |args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output_locked()
            .unwrap_or_else(|err| panic!("spawn git {args:?} failed: {err}"));
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "commit.gpgsign", "false"]);

    std::fs::write(repo.join("shared.rs"), "pub fn a() -> i32 { 1 }\n").expect("write shared.rs");
    run(&["add", "shared.rs"]);
    run(&["commit", "-m", "initial"]);

    // PR #42 on refs/waylode/pr/42/head touching shared.rs
    run(&["checkout", "-b", "tmp-pr-42"]);
    std::fs::write(repo.join("shared.rs"), "pub fn a() -> i32 { 42 }\n").expect("write 42");
    run(&["add", "shared.rs"]);
    run(&["commit", "-m", "pr 42"]);
    let oid_42 = run(&["rev-parse", "HEAD"]);
    run(&["update-ref", "refs/waylode/pr/42/head", &oid_42]);

    // PR #43 on refs/remotes/pr/43 also touching shared.rs (stack conflict with #42)
    run(&["checkout", "main"]);
    run(&["checkout", "-b", "tmp-pr-43"]);
    std::fs::write(repo.join("shared.rs"), "pub fn a() -> i32 { 43 }\n").expect("write 43");
    run(&["add", "shared.rs"]);
    run(&["commit", "-m", "pr 43"]);
    let oid_43 = run(&["rev-parse", "HEAD"]);
    run(&["update-ref", "refs/remotes/pr/43", &oid_43]);

    // Remove the temporary branch names so only PR refs & OIDs exist locally.
    run(&["checkout", "main"]);
    run(&["branch", "-D", "tmp-pr-42"]);
    run(&["branch", "-D", "tmp-pr-43"]);
    crate::test_support::trust_repo(&repo);

    // 1. Resolves PR #42 via refs/waylode/pr/42/head and detects overlap with PR #43.
    let report_42 = super::pr_triage::triage_pr_with_options(
        repo.to_str().expect("utf8"),
        &super::pr_triage::PrTriageRequest {
            pr_number: Some(42),
            head_oid: None,
            base_ref: Some("main"),
            head_ref: Some("nonexistent-remote-branch"),
            paths: None,
        },
        false,
        None,
        DEADLINE,
    )
    .expect("triage PR 42 via local ref");
    assert_eq!(report_42.diff.source, "branch_diff");
    assert_eq!(report_42.diff.file_count, 1);
    assert_eq!(report_42.stack_conflicts.conflicting_prs, 1);
    assert_eq!(report_42.stack_conflicts.items.len(), 1);
    assert_eq!(report_42.stack_conflicts.items[0].pr_number, 43);
    assert_eq!(
        report_42.stack_conflicts.items[0].paths,
        vec!["shared.rs".to_string()]
    );
    assert_ne!(report_42.deterministic_risk, "low");

    // 2. Resolves PR #43 via head_oid directly.
    let report_43 = super::pr_triage::triage_pr_with_options(
        repo.to_str().expect("utf8"),
        &super::pr_triage::PrTriageRequest {
            pr_number: Some(43),
            head_oid: Some(&oid_43),
            base_ref: Some("main"),
            head_ref: Some("missing-branch"),
            paths: None,
        },
        false,
        None,
        DEADLINE,
    )
    .expect("triage PR 43 via head_oid");
    assert_eq!(report_43.diff.source, "branch_diff");
    assert_eq!(report_43.diff.file_count, 1);

    // 3. Missing PR ref with no local commit -> empty diff -> deterministic_risk == "unknown" (never "low").
    let report_missing = super::pr_triage::triage_pr_with_options(
        repo.to_str().expect("utf8"),
        &super::pr_triage::PrTriageRequest {
            pr_number: Some(999),
            head_oid: None,
            base_ref: Some("main"),
            head_ref: Some("does-not-exist-locally"),
            paths: None,
        },
        false,
        None,
        DEADLINE,
    )
    .expect("triage missing PR degrades cleanly");
    assert_eq!(report_missing.diff.source, "empty");
    assert_eq!(report_missing.diff.file_count, 0);
    assert_eq!(report_missing.deterministic_risk, "unknown");

    // 4. Budgeted batch triage inspects local PRs and marks overflow entries "unknown" + budget_exhausted.
    let batch = super::pr_triage::triage_pr_batch_with_budget(
        repo.to_str().expect("utf8"),
        &[
            super::pr_triage::PrTriageBatchItemInput {
                number: 42,
                base_ref: Some("main".into()),
                head_ref: Some("missing".into()),
                head_oid: Some(oid_42.clone()),
            },
            super::pr_triage::PrTriageBatchItemInput {
                number: 43,
                base_ref: Some("main".into()),
                head_ref: Some("missing".into()),
                head_oid: Some(oid_43.clone()),
            },
        ],
        Duration::from_secs(5),
        4,
    )
    .expect("batch triage succeeds");
    assert_eq!(batch.items.len(), 2);
    assert!(!batch.budget_exhausted);
    assert_eq!(batch.triaged_count, 2);
    assert_eq!(batch.items[0].number, 42);
    assert_eq!(batch.items[0].stack_conflict_prs, 1);
    assert_eq!(batch.items[1].number, 43);
    assert_eq!(batch.items[1].stack_conflict_prs, 1);

    // Zero wall budget exhausts immediately and marks uninspected rows "unknown" with budget_exhausted.
    let exhausted = super::pr_triage::triage_pr_batch_with_budget(
        repo.to_str().expect("utf8"),
        &[super::pr_triage::PrTriageBatchItemInput {
            number: 42,
            base_ref: Some("main".into()),
            head_ref: Some("missing".into()),
            head_oid: Some(oid_42),
        }],
        Duration::ZERO,
        0,
    )
    .expect("budget-exhausted batch degrades cleanly");
    assert_eq!(exhausted.items.len(), 1);
    assert!(exhausted.budget_exhausted);
    assert_eq!(exhausted.items[0].deterministic_risk, "unknown");
    assert!(exhausted.items[0].budget_exhausted);
}

#[test]
fn pr_triage_caller_records_write_paired_decision_and_outcome_lines() {
    let dir = tempfile::tempdir().expect("temp dir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo dir");

    use crate::procguard::LockedSpawn as _;
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output_locked()
            .expect("spawn git");
        assert!(out.status.success(), "git {args:?} failed");
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("lib.rs"), "pub fn x() {}\n").expect("write");
    run(&["add", "lib.rs"]);
    run(&["commit", "-m", "init"]);
    run(&["checkout", "-b", "feat/record"]);
    std::fs::write(repo.join("lib.rs"), "pub fn x() { let _ = 1; }\n").expect("write");
    run(&["add", "lib.rs"]);
    run(&["commit", "-m", "feat"]);
    crate::test_support::trust_repo(&repo);

    let store_dir = dir.path().join("Lappi/heldout/caller-records/gitpulse");
    let writer_store = Store::new(store_dir.clone()).expect("held-out store");

    let _report = super::pr_triage::triage_pr_with_store(
        repo.to_str().expect("utf8"),
        &super::pr_triage::PrTriageRequest {
            pr_number: Some(77),
            head_oid: None,
            base_ref: Some("main"),
            head_ref: Some("feat/record"),
            paths: None,
        },
        false,
        None,
        DEADLINE,
        Some(&writer_store),
    )
    .expect("triage with recording");

    // Simulate a second process: fresh Store and PendingIndex pointing at the same store_dir.
    let reader_store = Store::new(store_dir.clone()).expect("fresh held-out store");
    let reader_pending = reader_store.pending_index();
    let appended = super::pr_triage::observe_pr_action(
        Some(&reader_store),
        &reader_pending,
        repo.to_str().expect("utf8"),
        &crate::github::PrAction::Review {
            number: 77,
            verdict: crate::github::PrReviewVerdict::Approve,
            body: String::new(),
            commit_id: None,
            comments: Vec::new(),
        },
    );
    assert_eq!(appended, Some(Appended::Written));
    // Consume-once across processes: a second action on the same PR writes nothing.
    let second = super::pr_triage::observe_pr_action(
        Some(&reader_store),
        &reader_pending,
        repo.to_str().expect("utf8"),
        &crate::github::PrAction::Review {
            number: 77,
            verdict: crate::github::PrReviewVerdict::Comment,
            body: String::new(),
            commit_id: None,
            comments: Vec::new(),
        },
    );
    assert_eq!(second, None);

    let files: Vec<PathBuf> = std::fs::read_dir(&store_dir)
        .expect("read store dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .collect();
    assert_eq!(files.len(), 1, "one daily jsonl file");
    let content = std::fs::read_to_string(&files[0]).expect("read jsonl");
    let lines: Vec<Value> = content
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid jsonl line"))
        .collect();
    assert_eq!(lines.len(), 2, "decision + outcome lines");
    assert_eq!(lines[0]["kind"], "decision");
    assert_eq!(lines[0]["decision_point"], super::request::PR_TRIAGE_TASK);
    assert_eq!(lines[0]["admission"], "not_admitted");
    assert_eq!(lines[1]["kind"], "outcome");
    assert_eq!(lines[1]["decision_point"], super::request::PR_TRIAGE_TASK);
    assert_eq!(lines[1]["record_id"], lines[0]["record_id"]);
    assert_eq!(lines[1]["observed"]["action"], "review");
    assert_eq!(lines[1]["observed"]["verdict"], "approve");
}

fn assert_caller_record_v1_contract(line: &Value, expected_kind: &str) {
    assert_eq!(line["record"], super::record::RECORD);
    assert_eq!(line["record_version"], super::record::RECORD_VERSION);
    assert_eq!(line["kind"], expected_kind);
    let record_id = line["record_id"].as_str().expect("record_id string");
    assert_eq!(record_id.len(), 32);
    assert!(record_id
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
    assert_eq!(line["app"], super::request::APP);
    assert!(!line["app_version"].as_str().unwrap_or("").is_empty());
    assert_eq!(line["decision_point"], super::request::PR_TRIAGE_TASK);
    assert!(!line["created_at"].as_str().unwrap_or("").is_empty());
    assert_eq!(line["admission"], super::record::ADMISSION_NOT_ADMITTED);
    assert_eq!(line["redaction"]["policy"], super::record::REDACTION_POLICY);
    assert!(line["redaction"]["fields_redacted"].is_u64());
    if expected_kind == "decision" {
        assert!(line["facts"].is_object());
        assert!(line["app_choice"].is_object());
        assert!(line["lappi"].is_object());
        assert!(line["lappi"]["asked"].is_boolean());
        assert!(line["lappi"]["reading"].is_string());
    } else {
        assert!(line["observed"].is_object());
    }
}

#[test]
fn pr_triage_batch_records_completed_items_skips_budget_exhausted_and_pairs_with_execute_plan() {
    use crate::github::orchestrate::{
        plan_dry_run, PrExecuteRequest, PrExecutionRefusal, PrMutationGates, PrPlanRequest,
        RemotePrExecutor,
    };
    use crate::procguard::LockedSpawn as _;

    struct OkExecutor;
    impl RemotePrExecutor for OkExecutor {
        fn run_mutation(
            &mut self,
            _repo: &Path,
            _pr_number: u64,
            _argv: &[String],
        ) -> Result<String, PrExecutionRefusal> {
            Ok("ok".to_string())
        }
    }

    struct OkGates;
    impl PrMutationGates for OkGates {
        fn target(
            &mut self,
            _repo_path: &str,
            _named: Option<&str>,
        ) -> Result<crate::github::GitHubRepoRef, crate::ipc_error::CommandError> {
            Ok(crate::github::GitHubRepoRef {
                host: "github.com".into(),
                owner: "acme".into(),
                name: "app".into(),
            })
        }
        fn guard(
            &mut self,
            _repo_path: &str,
            _argv: &[&str],
        ) -> Result<(), crate::ipc_error::CommandError> {
            Ok(())
        }
        fn merge_gate(
            &mut self,
            _repo_path: &str,
            _pr_number: u64,
            _head_sha: &str,
        ) -> Result<(), crate::ipc_error::CommandError> {
            Ok(())
        }
    }

    let dir = tempfile::tempdir().expect("temp dir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo dir");
    let run = |args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output_locked()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("base.txt"), "base\n").expect("write base");
    run(&["add", "base.txt"]);
    run(&["commit", "-m", "initial"]);

    // Create PR #1 and duplicate PR #2 with identical patch.
    run(&["checkout", "-b", "tmp-pr-1", "main"]);
    std::fs::write(repo.join("a.txt"), "same\n").expect("write a");
    run(&["add", "a.txt"]);
    run(&["commit", "-m", "pr 1"]);
    let sha1 = run(&["rev-parse", "HEAD"]);
    run(&["update-ref", "refs/waylode/pr/1/head", &sha1]);

    run(&["checkout", "-b", "tmp-pr-2", "main"]);
    std::fs::write(repo.join("a.txt"), "same\n").expect("write a dup");
    run(&["add", "a.txt"]);
    run(&["commit", "-m", "pr 2 dup"]);
    let sha2 = run(&["rev-parse", "HEAD"]);
    run(&["update-ref", "refs/waylode/pr/2/head", &sha2]);

    run(&["checkout", "main"]);
    run(&["branch", "-D", "tmp-pr-1"]);
    run(&["branch", "-D", "tmp-pr-2"]);
    crate::test_support::trust_repo(&repo);
    let repo_str = repo.to_str().expect("utf8");

    let batch_inputs = vec![
        super::pr_triage::PrTriageBatchItemInput {
            number: 1,
            base_ref: Some("main".into()),
            head_ref: None,
            head_oid: Some(sha1.clone()),
        },
        super::pr_triage::PrTriageBatchItemInput {
            number: 2,
            base_ref: Some("main".into()),
            head_ref: None,
            head_oid: Some(sha2.clone()),
        },
    ];

    // 1. Disabled / forced-off batch triage opens no store and writes zero files.
    let disabled_dir = dir.path().join("disabled/heldout/caller-records/gitpulse");
    let mut store_opened = false;
    let _ = super::pr_triage::triage_pr_batch_gated(
        repo_str,
        &batch_inputs,
        Duration::from_secs(5),
        4,
        &crate::tool_config::LappiSettings {
            record_caller_data: false,
            ..Default::default()
        },
        false,
        || {
            store_opened = true;
            None
        },
    )
    .expect("disabled batch triage");
    assert!(
        !store_opened,
        "record_caller_data=false must not open store"
    );
    assert!(!disabled_dir.exists());

    let _ = super::pr_triage::triage_pr_batch_gated(
        repo_str,
        &batch_inputs,
        Duration::from_secs(5),
        4,
        &crate::tool_config::LappiSettings {
            record_caller_data: true,
            ..Default::default()
        },
        true,
        || {
            store_opened = true;
            None
        },
    )
    .expect("forced-off batch triage");
    assert!(!store_opened, "LAPPI_COLLECT=0 must not open store");

    // 2. Budget-exhausted batch triage skips decision lines and pending entries.
    let exhausted_dir = dir.path().join("exhausted/heldout/caller-records/gitpulse");
    let exhausted_store = Store::new(exhausted_dir.clone()).expect("exhausted store");
    let exhausted = super::pr_triage::triage_pr_batch_with_store(
        repo_str,
        &batch_inputs,
        Duration::ZERO,
        0,
        Some(&exhausted_store),
    )
    .expect("budget-exhausted batch");
    assert!(exhausted.budget_exhausted);
    assert!(
        !exhausted_dir.exists(),
        "budget_exhausted items write nothing"
    );

    // 3. Enabled batch triage writes decision lines and registers pending keys on disk.
    let store_dir = dir.path().join("enabled/heldout/caller-records/gitpulse");
    let batch_store = Store::new(store_dir.clone()).expect("batch store");
    let batch = super::pr_triage::triage_pr_batch_with_store(
        repo_str,
        &batch_inputs,
        Duration::from_secs(5),
        4,
        Some(&batch_store),
    )
    .expect("enabled batch");
    assert_eq!(batch.triaged_count, 2);
    assert!(!batch.budget_exhausted);
    assert!(batch_store.pending_index().index_path().exists());

    // 4. Bulk execute_plan in a fresh Store instance emits paired merge + close_duplicate outcomes.
    let plan = plan_dry_run(&PrPlanRequest {
        repo_path: repo_str.to_string(),
        base_ref: Some("main".to_string()),
        merge_method: crate::github::orchestrate::PrMergeMethod::Squash,
        delete_branch: true,
        locked_branches: vec![],
        ..Default::default()
    })
    .expect("plan dry run");
    assert_eq!(plan.ready_to_merge, 1);
    assert_eq!(plan.duplicate_closures, 1);

    let receipt = format!("approved {}", plan.plan_hash);
    let exec_req = PrExecuteRequest {
        repo_path: repo_str.to_string(),
        base_ref: Some("main".to_string()),
        merge_method: crate::github::orchestrate::PrMergeMethod::Squash,
        delete_branch: true,
        locked_branches: vec![],
        plan_hash: plan.plan_hash.clone(),
        approval_receipt: receipt,
        expected_head_shas: std::collections::BTreeMap::from([(1, sha1), (2, sha2)]),
        rate_limit_delay_ms: Some(0),
        ..Default::default()
    };

    let exec_store = Store::new(store_dir.clone()).expect("fresh exec store");
    let exec_pending = exec_store.pending_index();
    let res = crate::github::orchestrate::execute_plan_with_observer(
        &exec_req,
        &mut OkExecutor,
        &mut OkGates,
        &mut |repo_path, observed| {
            super::pr_triage::observe_pr_observed_action(
                Some(&exec_store),
                &exec_pending,
                repo_path,
                observed,
                super::record::now_epoch_secs(),
            );
        },
    )
    .expect("execute_plan");
    assert!(res.ok, "unexpected refusal: {:?}", res.refusal);
    assert_eq!(res.executed_count, 2);

    let jsonl_files: Vec<PathBuf> = std::fs::read_dir(&store_dir)
        .expect("read store dir")
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().and_then(|e| e.to_str()) == Some("jsonl"))
        .collect();
    assert_eq!(jsonl_files.len(), 1);
    let content = std::fs::read_to_string(&jsonl_files[0]).expect("read jsonl");
    let lines: Vec<Value> = content
        .lines()
        .map(|l| serde_json::from_str(l).expect("valid jsonl"))
        .collect();
    assert_eq!(lines.len(), 4, "2 batch decisions + 2 bulk plan outcomes");

    assert_caller_record_v1_contract(&lines[0], "decision");
    assert_caller_record_v1_contract(&lines[1], "decision");
    assert_eq!(lines[0]["lappi"]["reading"], "not_asked");
    assert_eq!(lines[1]["lappi"]["reading"], "not_asked");

    assert_caller_record_v1_contract(&lines[2], "outcome");
    assert_caller_record_v1_contract(&lines[3], "outcome");

    let decision_ids: std::collections::BTreeSet<&str> = lines[..2]
        .iter()
        .map(|l| l["record_id"].as_str().unwrap())
        .collect();
    for outcome in &lines[2..] {
        let oid = outcome["record_id"].as_str().unwrap();
        assert!(
            decision_ids.contains(oid),
            "outcome record_id {oid} must match a batch decision"
        );
    }

    let merge_outcome = lines[2..]
        .iter()
        .find(|l| l["observed"]["action"] == "merge")
        .expect("merge outcome");
    assert_eq!(merge_outcome["observed"]["pr_number"], 1);
    assert_eq!(merge_outcome["observed"]["merge_method"], "squash");
    assert_eq!(merge_outcome["observed"]["delete_branch"], true);
    assert_eq!(merge_outcome["observed"]["override_preflight"], false);

    let close_outcome = lines[2..]
        .iter()
        .find(|l| l["observed"]["action"] == "close_duplicate")
        .expect("close_duplicate outcome");
    assert_eq!(close_outcome["observed"]["pr_number"], 2);
    assert_eq!(close_outcome["observed"]["duplicate_of"], 1);
}

#[test]
fn pr_triage_disabled_between_triage_and_merge_consumes_stale_entry_without_writing() {
    let dir = tempfile::tempdir().expect("temp dir");
    let store_dir = dir.path().join("heldout/caller-records/gitpulse");
    let store = Store::new(store_dir.clone()).expect("heldout store");
    let pending = store.pending_index();

    let repo_path = dir.path().join("repo");
    std::fs::create_dir_all(&repo_path).expect("mkdir repo");
    let repo_str = repo_path.to_str().expect("utf8");

    // 0. When no pending index exists on disk and recording is off (or LAPPI_COLLECT=0),
    //    observing an outcome creates no store directory or files.
    let untouched_dir = dir.path().join("untouched/heldout/caller-records/gitpulse");
    for (record_flag, forced_off) in [(false, false), (true, true)] {
        let mut opened = false;
        let none = super::pr_triage::record_pr_outcome_gated(
            &crate::tool_config::LappiSettings {
                record_caller_data: record_flag,
                ..Default::default()
            },
            forced_off,
            || {
                opened = true;
                None
            },
            || Some(super::record::PendingIndex::new(untouched_dir.clone())),
            repo_str,
            &super::record::PrTriageObservedAction::Merge {
                pr_number: 55,
                method: crate::github::PrMergeMethod::Squash,
                delete_branch: false,
                override_preflight: false,
            },
        );
        assert_eq!(none, None);
        assert!(!opened, "disabled or forced-off must not open Store");
        assert!(
            !untouched_dir.exists(),
            "no store dir or files created when pending index does not exist"
        );
    }

    // Expired entry (>6h) returns None and appends zero orphaned outcome lines.
    let now = super::record::now_epoch_secs();
    let key_expired = format!("{}#56", super::repo_key(repo_str));
    pending
        .remember(&key_expired, "b".repeat(32), now)
        .expect("remember expiring");
    let expired_res = super::pr_triage::observe_pr_observed_action(
        Some(&store),
        &pending,
        repo_str,
        &super::record::PrTriageObservedAction::Merge {
            pr_number: 56,
            method: crate::github::PrMergeMethod::Squash,
            delete_branch: false,
            override_preflight: false,
        },
        now + super::record::PendingIndex::TTL.as_secs(),
    );
    assert_eq!(expired_res, None);

    // Seed a pending entry as if triage ran while recording was enabled.
    let key = format!("{}#55", super::repo_key(repo_str));
    pending
        .remember(&key, "a".repeat(32), now)
        .expect("remember");

    // Now recording is disabled: merge consumes the stale entry on disk and writes no outcome.
    let mut store_opened = false;
    assert!(
        !store.pending_index().index_path().starts_with(store.dir()),
        "PendingIndex must be relocated outside Store::dir()"
    );
    let res = super::pr_triage::record_pr_outcome_gated(
        &crate::tool_config::LappiSettings {
            record_caller_data: false,
            ..Default::default()
        },
        false,
        || {
            store_opened = true;
            Some(&store)
        },
        || Some(super::record::PendingIndex::for_store_dir(&store_dir)),
        repo_str,
        &super::record::PrTriageObservedAction::Merge {
            pr_number: 55,
            method: crate::github::PrMergeMethod::Squash,
            delete_branch: false,
            override_preflight: false,
        },
    );
    assert_eq!(res, None);
    assert!(!store_opened, "recording off must not open Store");

    // Re-enabling recording later cannot pair a subsequent action with the stale triage.
    let after_reenable = super::pr_triage::observe_pr_observed_action(
        Some(&store),
        &pending,
        repo_str,
        &super::record::PrTriageObservedAction::Merge {
            pr_number: 55,
            method: crate::github::PrMergeMethod::Squash,
            delete_branch: false,
            override_preflight: false,
        },
        super::record::now_epoch_secs(),
    );
    assert_eq!(after_reenable, None);
    // The pending index lives elsewhere, so nothing at all made the store's folder.
    assert!(!store_dir.exists(), "zero jsonl lines written");
}

#[test]
fn pr_triage_corrupt_pending_index_recovers_without_failing_actions() {
    let dir = tempfile::tempdir().expect("temp dir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo dir");

    use crate::procguard::LockedSpawn as _;
    let run = |args: &[&str]| {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output_locked()
            .expect("spawn git");
        assert!(out.status.success(), "git {args:?} failed");
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("f.rs"), "pub fn f() {}\n").expect("write");
    run(&["add", "f.rs"]);
    run(&["commit", "-m", "init"]);
    run(&["checkout", "-b", "feat/corrupt"]);
    std::fs::write(repo.join("f.rs"), "pub fn f() { let _ = 1; }\n").expect("write");
    run(&["add", "f.rs"]);
    run(&["commit", "-m", "feat"]);
    crate::test_support::trust_repo(&repo);
    let repo_str = repo.to_str().expect("utf8");

    let store_dir = dir.path().join("heldout/caller-records/gitpulse");
    std::fs::create_dir_all(&store_dir).expect("mkdir store");
    let store = Store::new(store_dir.clone()).expect("heldout store");
    let pending = store.pending_index();

    // Corrupt the pending index file on disk.
    std::fs::create_dir_all(pending.index_path().parent().expect("index dir"))
        .expect("mkdir pending");
    std::fs::write(pending.index_path(), b"{{corrupt-json").expect("corrupt index");

    // Observing an action returns None without panicking and resets the corrupt file.
    let res = super::pr_triage::observe_pr_action(
        Some(&store),
        &pending,
        repo_str,
        &crate::github::PrAction::Merge {
            number: 88,
            method: crate::github::PrMergeMethod::Merge,
            delete_branch: false,
            head_oid: String::new(),
            override_preflight: false,
            override_reason: None,
        },
    );
    assert_eq!(res, None);

    // Corrupt again and run triage: triage succeeds and recreates a valid index that pairs.
    std::fs::write(pending.index_path(), b"broken").expect("corrupt index again");
    let _report = super::pr_triage::triage_pr_with_store(
        repo_str,
        &super::pr_triage::PrTriageRequest {
            pr_number: Some(88),
            head_oid: None,
            base_ref: Some("main"),
            head_ref: Some("feat/corrupt"),
            paths: None,
        },
        false,
        None,
        DEADLINE,
        Some(&store),
    )
    .expect("triage succeeds despite corrupt index");

    let paired = super::pr_triage::observe_pr_action(
        Some(&store),
        &pending,
        repo_str,
        &crate::github::PrAction::Merge {
            number: 88,
            method: crate::github::PrMergeMethod::Merge,
            delete_branch: false,
            head_oid: String::new(),
            override_preflight: false,
            override_reason: None,
        },
    );
    assert_eq!(paired, Some(Appended::Written));
}

#[test]
fn production_lappi_backend_persists_switches_and_reports_socket_availability() {
    use super::backend::{LappiBackend as _, ProductionLappiBackend};

    let serial = crate::test_support::env::env_serial();
    let dir = tempfile::tempdir().expect("temp dir");
    let config_path = dir.path().join("tools.json");
    let sock_path = dir.path().join("qd.sock");
    let _env = crate::test_support::env::bind_env(&serial)
        .set(crate::tool_config::TOOL_CONFIG_ENV, &config_path)
        .set(client::SOCKET_ENV, &sock_path)
        .invalidating(crate::tool_config::invalidate_cache);
    crate::tool_config::invalidate_cache();

    let backend = ProductionLappiBackend::new();
    let initial = backend.load().expect("initial load");
    assert_eq!(
        initial.settings,
        crate::tool_config::LappiSettings::default()
    );
    assert!(!initial.socket_available);

    // Create a dummy socket path on disk to verify socket_available reflects live presence.
    std::fs::write(&sock_path, b"").expect("touch socket path");
    let next = crate::tool_config::LappiSettings {
        ask_on_ambiguous_commit_type: true,
        ask_on_pr_triage: true,
        record_caller_data: false,
        ..Default::default()
    };
    let saved = backend.save(next.clone()).expect("save settings");
    assert_eq!(saved.settings, next);
    assert!(saved.socket_available);

    // Simulate app restart by clearing the config cache and loading again.
    crate::tool_config::invalidate_cache();
    let reloaded = backend.load().expect("reload after restart");
    assert_eq!(reloaded.settings, next);
}

fn assert_pr_triage_record_shape(line: &[u8]) -> Value {
    assert!(line.len() <= record::MAX_RECORD_BYTES);
    let value: Value = serde_json::from_slice(line).expect("a JSON line");
    assert_eq!(value["record"], "lappi.caller_record");
    assert_eq!(value["record_version"], 1);
    assert_eq!(value["admission"], "not_admitted");
    assert_eq!(value["app"], "gitpulse");
    assert_eq!(value["decision_point"], super::request::PR_TRIAGE_TASK);
    assert_eq!(value["redaction"]["policy"], "gitpulse.ledger.redact");
    assert!(value["redaction"]["fields_redacted"].is_u64());
    assert_eq!(
        keys(&value["redaction"]),
        set(&["policy", "fields_redacted"])
    );
    let id = value["record_id"].as_str().expect("record_id");
    assert_eq!(id.len(), 32);
    match value["kind"].as_str() {
        Some("decision") => {
            assert_eq!(keys(&value), set(&DECISION_KEYS));
            assert_eq!(keys(&value["lappi"]), set(&LAPPI_KEYS));
        }
        Some("outcome") => assert_eq!(keys(&value), set(&OUTCOME_KEYS)),
        other => panic!("unknown kind {other:?}"),
    }
    value
}

fn init_pr_triage_repo() -> (tempfile::TempDir, PathBuf, String) {
    let dir = tempfile::tempdir().expect("temp dir");
    let repo = dir.path().join("repo");
    std::fs::create_dir_all(&repo).expect("create repo dir");

    use crate::procguard::LockedSpawn as _;
    let run = |args: &[&str]| -> String {
        let out = std::process::Command::new("git")
            .current_dir(&repo)
            .args(args)
            .output_locked()
            .unwrap_or_else(|err| panic!("spawn git {args:?} failed: {err}"));
        assert!(
            out.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    run(&["config", "commit.gpgsign", "false"]);

    std::fs::write(repo.join("lib.rs"), "pub fn v() -> i32 { 1 }\n").expect("write lib.rs");
    run(&["add", "lib.rs"]);
    run(&["commit", "-m", "initial"]);

    // Commit on a temporary branch, pin its SHA under refs/waylode/pr/42/head,
    // and delete the local branch so only the Waylode PR ref and commit object exist.
    run(&["checkout", "-b", "tmp/pr42"]);
    std::fs::write(repo.join("lib.rs"), "pub fn v() -> i32 { 2 }\n").expect("update lib.rs");
    std::fs::write(repo.join("extra.rs"), "pub fn e() {}\n").expect("write extra.rs");
    run(&["add", "lib.rs", "extra.rs"]);
    run(&["commit", "-m", "feat: pr 42"]);
    let head_sha = run(&["rev-parse", "HEAD"]);
    run(&["update-ref", "refs/waylode/pr/42/head", &head_sha]);
    run(&["update-ref", "refs/remotes/pr/43", &head_sha]);
    run(&["checkout", "main"]);
    run(&["branch", "-D", "tmp/pr42"]);

    crate::test_support::trust_repo(&repo);
    (dir, repo, head_sha)
}

#[test]
fn pr_triage_returns_unknown_risk_for_unfetched_branch_with_no_paths() {
    let (_dir, repo, _head_sha) = init_pr_triage_repo();
    let report = super::pr_triage::triage_pr_with_options(
        repo.to_str().expect("utf8"),
        &super::pr_triage::PrTriageRequest {
            pr_number: Some(999),
            base_ref: Some("main"),
            head_ref: Some("feat/not-fetched"),
            head_oid: Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"),
            paths: None,
        },
        false,
        None,
        DEADLINE,
    )
    .expect("triage succeeds");

    assert_eq!(report.diff.source, "empty");
    assert_eq!(report.diff.file_count, 0);
    assert_eq!(report.deterministic_risk, "unknown");
    assert!(
        report
            .reasons
            .iter()
            .any(|r| r.contains("No local ref or diff paths")),
        "{:?}",
        report.reasons
    );
}

#[test]
fn pr_triage_resolves_canonical_waylode_pr_ref_legacy_ref_and_head_oid() {
    let (_dir, repo, head_sha) = init_pr_triage_repo();
    let repo_str = repo.to_str().expect("utf8");

    // Canonical refs/waylode/pr/<n>/head resolution.
    let canonical = super::pr_triage::triage_pr_with_options(
        repo_str,
        &super::pr_triage::PrTriageRequest {
            pr_number: Some(42),
            base_ref: Some("main"),
            head_ref: Some("feat/unfetched-remote-name"),
            head_oid: None,
            paths: None,
        },
        false,
        None,
        DEADLINE,
    )
    .expect("canonical PR ref resolves locally");
    assert_eq!(canonical.diff.source, "branch_diff");
    assert_eq!(canonical.diff.file_count, 2);
    assert_eq!(canonical.deterministic_risk, "low");

    // Legacy refs/remotes/pr/<n> resolution.
    let legacy = super::pr_triage::triage_pr_with_options(
        repo_str,
        &super::pr_triage::PrTriageRequest {
            pr_number: Some(43),
            base_ref: Some("main"),
            head_ref: Some("feat/unfetched-remote-name"),
            head_oid: None,
            paths: None,
        },
        false,
        None,
        DEADLINE,
    )
    .expect("legacy PR ref resolves locally");
    assert_eq!(legacy.diff.source, "branch_diff");
    assert_eq!(legacy.diff.file_count, 2);

    // Direct head_oid resolution when commit exists locally.
    let by_oid = super::pr_triage::triage_pr_with_options(
        repo_str,
        &super::pr_triage::PrTriageRequest {
            pr_number: None,
            base_ref: Some("main"),
            head_ref: Some("feat/unfetched-remote-name"),
            head_oid: Some(&head_sha),
            paths: None,
        },
        false,
        None,
        DEADLINE,
    )
    .expect("local head_oid resolves locally");
    assert_eq!(by_oid.diff.source, "branch_diff");
    assert_eq!(by_oid.diff.file_count, 2);
}

#[test]
fn pr_triage_records_paired_decision_and_review_or_merge_outcomes_and_respects_gates() {
    let _env = crate::test_support::env::env_serial();
    let (_dir, repo, _head_sha) = init_pr_triage_repo();
    let repo_str = repo.to_str().expect("utf8");
    let (_store_root, store) = held_out_store();

    // 1. Recording disabled or forced off never looks up the store.
    for (record_flag, forced_off) in [(false, false), (true, true)] {
        let settings = crate::tool_config::LappiSettings {
            ask_on_pr_triage: false,
            record_caller_data: record_flag,
            ..Default::default()
        };
        let report = super::pr_triage::triage_pr_gated(
            repo_str,
            &super::pr_triage::PrTriageRequest {
                pr_number: Some(42),
                base_ref: Some("main"),
                head_ref: None,
                head_oid: None,
                paths: None,
            },
            &settings,
            forced_off,
            |_, _| panic!("recording and asking are off, yet transport was resolved"),
            DEADLINE,
        )
        .expect("triage succeeds with recording off");
        assert_eq!(report.diff.source, "branch_diff");
        assert!(
            !store.pending_index().index_path().exists(),
            "no pending index created when gated off"
        );
        assert!(!store.dir().exists(), "no store created when gated off");
    }

    // 2. Recording enabled writes decision + paired review outcome.
    let enabled = crate::tool_config::LappiSettings {
        ask_on_pr_triage: false,
        record_caller_data: true,
        ..Default::default()
    };
    let report = super::pr_triage::triage_pr_gated(
        repo_str,
        &super::pr_triage::PrTriageRequest {
            pr_number: Some(42),
            base_ref: Some("main"),
            head_ref: None,
            head_oid: None,
            paths: None,
        },
        &enabled,
        false,
        |_, recording| {
            assert!(recording);
            (None, Some(&store))
        },
        DEADLINE,
    )
    .expect("triage succeeds with recording on");
    assert_eq!(report.deterministic_risk, "low");

    let review_action = crate::github::PrAction::Review {
        number: 42,
        verdict: crate::github::PrReviewVerdict::Approve,
        body: "secret review body with ghp_0123456789abcdefghijklmnopqrstuvwxyzA".to_string(),
        commit_id: None,
        comments: Vec::new(),
    };
    let review_appended = super::pr_triage::observe_pr_action(
        Some(&store),
        &store.pending_index(),
        repo_str,
        &review_action,
    );
    assert_eq!(review_appended, Some(Appended::Written));

    // A second outcome for the same PR does not double-pair.
    assert_eq!(
        super::pr_triage::observe_pr_action(
            Some(&store),
            &store.pending_index(),
            repo_str,
            &review_action,
        ),
        None
    );

    // 3. Triage again and pair with a Merge action.
    super::pr_triage::triage_pr_gated(
        repo_str,
        &super::pr_triage::PrTriageRequest {
            pr_number: Some(43),
            base_ref: Some("main"),
            head_ref: None,
            head_oid: None,
            paths: None,
        },
        &enabled,
        false,
        |_, _| (None, Some(&store)),
        DEADLINE,
    )
    .expect("second triage succeeds");
    let merge_observed = super::record::PrTriageObservedAction::Merge {
        pr_number: 43,
        method: crate::github::PrMergeMethod::Squash,
        delete_branch: true,
        override_preflight: false,
    };
    assert_eq!(
        super::pr_triage::record_pr_outcome_gated(
            &enabled,
            false,
            || Some(&store),
            || Some(store.pending_index()),
            repo_str,
            &merge_observed,
        ),
        Some(Appended::Written)
    );

    let lines = read_store(&store);
    assert_eq!(lines.len(), 4);
    let d1 = assert_pr_triage_record_shape(lines[0].as_bytes());
    let o1 = assert_pr_triage_record_shape(lines[1].as_bytes());
    assert_eq!(d1["record_id"], o1["record_id"]);
    assert_eq!(d1["app_choice"]["deterministic_risk"], "low");
    assert_eq!(d1["facts"]["diff_source"], "branch_diff");
    assert_eq!(d1["facts"]["file_count"], 2);
    assert_eq!(o1["observed"]["action"], "review");
    assert_eq!(o1["observed"]["verdict"], "approve");
    assert!(
        !lines[1].contains("secret review body") && !lines[1].contains("ghp_"),
        "review body must never appear in outcome record: {}",
        lines[1]
    );

    let d2 = assert_pr_triage_record_shape(lines[2].as_bytes());
    let o2 = assert_pr_triage_record_shape(lines[3].as_bytes());
    assert_eq!(d2["record_id"], o2["record_id"]);
    assert_eq!(o2["observed"]["action"], "merge");
    assert_eq!(o2["observed"]["merge_method"], "squash");
    assert_eq!(o2["observed"]["delete_branch"], true);
}
