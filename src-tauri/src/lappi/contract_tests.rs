// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Golden contract tests pinning GitPulse's Rust Lappi client and caller-record
//! store against the canonical Lappi contract bundle mirrored from
//! `DevCouncil/protocols/lappi/` into `contracts/`.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::time::Duration;

use serde::Deserialize;

use super::client::{
    self, NotAskedReason, Outcome, UnavailableReason, MAX_PAYLOAD_BYTES, SCHEMA_VERSION,
    SOCKET_ENV, SOCKET_RELATIVE_TO_HOME,
};
#[cfg(unix)]
use super::record::Appended;
use super::record::{
    self, Store, ADMISSION_NOT_ADMITTED, MAX_DAY_FILE_BYTES, MAX_RECORD_BYTES, MAX_STORE_BYTES,
    RECORD, RECORD_VERSION, STORE_RELATIVE_TO_HOME,
};

const WIRE_SCHEMA_JSON: &str = include_str!("../../../contracts/lappi.wire.schema.json");
const TASKS_SCHEMA_JSON: &str = include_str!("../../../contracts/lappi.tasks.schema.json");
const RECORD_SCHEMA_JSON: &str = include_str!("../../../contracts/lappi.caller-record.schema.json");
const PR_TRIAGE_SCHEMA_JSON: &str =
    include_str!("../../../contracts/lappi.pr-triage.v1.schema.json");
const GOLDEN_JSON: &str = include_str!("../../../contracts/lappi.golden.v1.json");

#[derive(Deserialize)]
struct WireSchema {
    #[serde(rename = "x-lappi-wire")]
    wire: WireConstants,
}

#[derive(Deserialize)]
struct RecordSchema {
    #[serde(rename = "x-lappi-caller-record")]
    caller_record: CallerRecordConstants,
}

#[derive(Deserialize)]
struct WireConstants {
    schema_version: u64,
    max_payload_bytes: usize,
    socket_env: String,
    default_socket_relative_to_home: String,
    outcomes: Vec<String>,
    unavailable_reasons: Vec<String>,
}

#[derive(Deserialize)]
struct CallerRecordConstants {
    record: String,
    record_version: u64,
    admission: String,
    store_relative_to_home: String,
    held_out_markers: Vec<String>,
    store_file_extension: String,
    max_record_bytes: usize,
    max_day_file_bytes: u64,
    max_store_bytes: u64,
}

#[derive(Deserialize)]
struct SlotSpec {
    name: String,
}

#[derive(Deserialize)]
struct ReplyVector {
    name: String,
    slot_spec: SlotSpec,
    raw_reply: String,
    expected_outcome: String,
    expected_kind: Option<String>,
    expected_backend: Option<String>,
    expected_choice: Option<String>,
}

#[derive(Deserialize)]
struct NotAskedVector {
    name: String,
    payload_bytes: usize,
    expected_outcome: String,
}

#[derive(Deserialize)]
struct RecordOverCap {
    #[cfg(unix)]
    line_bytes: usize,
    max_record_bytes: usize,
}

#[cfg(unix)]
#[derive(Deserialize)]
struct FileCap {
    existing_bytes: u64,
    append_bytes: usize,
}

#[cfg(unix)]
#[derive(Deserialize)]
struct StoreAccounting {
    files: Vec<AccountedFile>,
    counted_bytes: u64,
}

#[cfg(unix)]
#[derive(Deserialize)]
struct AccountedFile {
    path: String,
    bytes: u64,
}

#[derive(Deserialize)]
struct HeldOutPathCase {
    relative_path: String,
    allowed: bool,
}

#[derive(Deserialize)]
struct CapErrorVectors {
    record_over_cap: RecordOverCap,
    #[cfg(unix)]
    day_file_over_cap: FileCap,
    #[cfg(unix)]
    store_over_cap: FileCap,
    #[cfg(unix)]
    store_accounting: StoreAccounting,
    held_out_path_cases: Vec<HeldOutPathCase>,
}

#[derive(Deserialize)]
struct TasksSchema {
    #[serde(rename = "x-lappi-tasks")]
    tasks: TaskRegistry,
}

#[derive(Deserialize, PartialEq, Debug)]
struct TaskSlotSpec {
    name: String,
    #[serde(rename = "type")]
    slot_type: String,
    #[serde(default)]
    options: Option<Vec<String>>,
}

#[derive(Deserialize, PartialEq, Debug)]
struct TaskContract {
    schema_version: u64,
    task: String,
    question: String,
    route: String,
    slots: Vec<TaskSlotSpec>,
    #[serde(default)]
    clean_option: Option<String>,
    #[serde(default)]
    pass_option: Option<String>,
    #[serde(default)]
    escalate_option: Option<String>,
}

#[derive(Deserialize, PartialEq, Debug)]
struct TaskRegistry {
    registry_version: u64,
    tasks: std::collections::BTreeMap<String, TaskContract>,
}

#[derive(Deserialize)]
struct PrTriageRequestVector {
    name: String,
    context_utf8: String,
    expected_request: serde_json::Value,
}

#[derive(Deserialize)]
struct PrTriageReplyVector {
    name: String,
    raw_reply: String,
    expected_outcome: String,
    expected_decision: String,
    expected_pass: bool,
    expected_escalate: bool,
}

#[derive(Deserialize)]
struct PrTriageCallerRecordVector {
    #[cfg(unix)]
    name: String,
    #[cfg(unix)]
    record: serde_json::Value,
}

#[derive(Deserialize)]
struct PrTriageVectors {
    request_vectors: Vec<PrTriageRequestVector>,
    reply_vectors: Vec<PrTriageReplyVector>,
    caller_record_vectors: Vec<PrTriageCallerRecordVector>,
}

#[derive(Deserialize)]
struct GoldenBundle {
    schema_version: u64,
    wire_constants: WireConstants,
    caller_record_constants: CallerRecordConstants,
    reply_vectors: Vec<ReplyVector>,
    not_asked_vectors: Vec<NotAskedVector>,
    cap_error_vectors: CapErrorVectors,
    task_registry: TaskRegistry,
    pr_triage_vectors: PrTriageVectors,
}

#[test]
fn rust_lappi_constants_match_canonical_schemas_and_golden_bundle() {
    let wire: WireSchema = serde_json::from_str(WIRE_SCHEMA_JSON).expect("valid wire schema");
    let rec: RecordSchema =
        serde_json::from_str(RECORD_SCHEMA_JSON).expect("valid caller-record schema");
    let golden: GoldenBundle = serde_json::from_str(GOLDEN_JSON).expect("valid golden bundle");

    assert_eq!(golden.schema_version, 1);

    // Wire constants parity.
    assert_eq!(SCHEMA_VERSION, wire.wire.schema_version);
    assert_eq!(SCHEMA_VERSION, golden.wire_constants.schema_version);
    assert_eq!(MAX_PAYLOAD_BYTES, wire.wire.max_payload_bytes);
    assert_eq!(MAX_PAYLOAD_BYTES, golden.wire_constants.max_payload_bytes);
    assert_eq!(SOCKET_ENV, wire.wire.socket_env);
    assert_eq!(SOCKET_ENV, golden.wire_constants.socket_env);
    assert_eq!(
        SOCKET_RELATIVE_TO_HOME,
        wire.wire.default_socket_relative_to_home
    );
    assert_eq!(
        SOCKET_RELATIVE_TO_HOME,
        golden.wire_constants.default_socket_relative_to_home
    );

    let rust_outcomes = vec![
        Outcome::ModelAnswered {
            backend: String::new(),
            slots: serde_json::Map::new(),
        }
        .reading()
        .to_string(),
        Outcome::ModelAbstained {
            backend: String::new(),
            slots: serde_json::Map::new(),
        }
        .reading()
        .to_string(),
        Outcome::RequestRefused {
            kind: String::new(),
        }
        .reading()
        .to_string(),
        Outcome::BackendFailed {
            kind: String::new(),
        }
        .reading()
        .to_string(),
        Outcome::Unavailable {
            reason: UnavailableReason::SocketNotFound,
        }
        .reading()
        .to_string(),
        Outcome::NotAsked {
            reason: NotAskedReason::Disabled,
        }
        .reading()
        .to_string(),
    ];
    assert_eq!(rust_outcomes, wire.wire.outcomes);
    assert_eq!(rust_outcomes, golden.wire_constants.outcomes);

    let rust_unavailable = vec![
        UnavailableReason::SocketNotFound.as_str().to_string(),
        UnavailableReason::ConnectRefused.as_str().to_string(),
        UnavailableReason::Deadline.as_str().to_string(),
        UnavailableReason::ClosedWithoutReply.as_str().to_string(),
        UnavailableReason::ReplyOverCap.as_str().to_string(),
        UnavailableReason::ReplyUnparseable.as_str().to_string(),
    ];
    assert_eq!(rust_unavailable, wire.wire.unavailable_reasons);
    assert_eq!(rust_unavailable, golden.wire_constants.unavailable_reasons);

    // Caller-record constants parity.
    assert_eq!(RECORD, rec.caller_record.record);
    assert_eq!(RECORD, golden.caller_record_constants.record);
    assert_eq!(RECORD_VERSION, rec.caller_record.record_version);
    assert_eq!(
        RECORD_VERSION,
        golden.caller_record_constants.record_version
    );
    assert_eq!(ADMISSION_NOT_ADMITTED, rec.caller_record.admission);
    assert_eq!(
        ADMISSION_NOT_ADMITTED,
        golden.caller_record_constants.admission
    );
    assert_eq!(
        STORE_RELATIVE_TO_HOME,
        rec.caller_record.store_relative_to_home
    );
    assert_eq!(
        STORE_RELATIVE_TO_HOME,
        golden.caller_record_constants.store_relative_to_home
    );
    assert_eq!(
        record::STORE_FILE_EXTENSION,
        rec.caller_record.store_file_extension
    );
    assert_eq!(
        record::STORE_FILE_EXTENSION,
        golden.caller_record_constants.store_file_extension
    );
    assert_eq!(MAX_RECORD_BYTES, rec.caller_record.max_record_bytes);
    assert_eq!(
        MAX_RECORD_BYTES,
        golden.caller_record_constants.max_record_bytes
    );
    assert_eq!(MAX_DAY_FILE_BYTES, rec.caller_record.max_day_file_bytes);
    assert_eq!(
        MAX_DAY_FILE_BYTES,
        golden.caller_record_constants.max_day_file_bytes
    );
    assert_eq!(MAX_STORE_BYTES, rec.caller_record.max_store_bytes);
    assert_eq!(
        MAX_STORE_BYTES,
        golden.caller_record_constants.max_store_bytes
    );

    // Every canonical held-out marker must be accepted by Store::new.
    assert_eq!(
        rec.caller_record.held_out_markers,
        golden.caller_record_constants.held_out_markers
    );
    for marker in &golden.caller_record_constants.held_out_markers {
        let dir = PathBuf::from(format!("/tmp/lappi-test/{marker}/caller-records/gitpulse"));
        assert!(
            Store::new(dir).is_ok(),
            "Store::new rejected canonical held-out marker {marker}"
        );
    }
}

#[test]
fn rust_lappi_client_matches_canonical_golden_reply_and_not_asked_vectors() {
    let golden: GoldenBundle = serde_json::from_str(GOLDEN_JSON).expect("valid golden bundle");
    let mut seen_outcomes = BTreeSet::new();

    for vec in &golden.reply_vectors {
        let outcome = client::parse_reply(vec.raw_reply.as_bytes());
        assert_eq!(
            outcome.reading(),
            vec.expected_outcome,
            "vector {}: reading mismatch",
            vec.name
        );
        assert_eq!(
            outcome.kind(),
            vec.expected_kind.as_deref(),
            "vector {}: kind mismatch",
            vec.name
        );
        let got_backend = outcome.answer().map(|(backend, _)| backend);
        assert_eq!(
            got_backend,
            vec.expected_backend.as_deref(),
            "vector {}: backend mismatch",
            vec.name
        );
        assert_eq!(
            outcome.chosen(&vec.slot_spec.name),
            vec.expected_choice.as_deref(),
            "vector {}: choice mismatch",
            vec.name
        );
        seen_outcomes.insert(vec.expected_outcome.clone());
    }

    for vec in &golden.not_asked_vectors {
        let line = vec![b'x'; vec.payload_bytes];
        let outcome = client::ask(
            PathBuf::from("/tmp/lappi-absent.sock").as_path(),
            &line,
            Duration::from_secs(1),
        );
        assert_eq!(
            outcome.reading(),
            vec.expected_outcome,
            "not_asked vector {}: reading mismatch",
            vec.name
        );
        seen_outcomes.insert(vec.expected_outcome.clone());
    }

    for outcome in &golden.wire_constants.outcomes {
        assert!(
            seen_outcomes.contains(outcome),
            "golden vectors did not cover outcome {outcome}"
        );
    }
}

#[test]
fn rust_lappi_store_matches_canonical_golden_cap_and_held_out_vectors() {
    let golden: GoldenBundle = serde_json::from_str(GOLDEN_JSON).expect("valid golden bundle");
    let caps = &golden.cap_error_vectors;

    // Held-out path marker validation.
    for case in &caps.held_out_path_cases {
        let path = PathBuf::from("/tmp/lappi-contract").join(&case.relative_path);
        let res = Store::new(path);
        assert_eq!(
            res.is_ok(),
            case.allowed,
            "held-out path case {} expected allowed={}",
            case.relative_path,
            case.allowed
        );
    }

    assert_eq!(caps.record_over_cap.max_record_bytes, MAX_RECORD_BYTES);

    #[cfg(unix)]
    {
        // Skip cap append assertions if LAPPI_COLLECT=0 is set in the environment.
        if record::collect_forced_off() {
            return;
        }

        // Record over cap (> 64 KiB).
        let rec_dir = tempfile::tempdir().expect("tempdir");
        let rec_store = Store::new(rec_dir.path().join("heldout/caller-records/gitpulse"))
            .expect("heldout store");
        let over_line = vec![b'a'; caps.record_over_cap.line_bytes];
        assert_eq!(
            rec_store.append("2026-10-06", &over_line).expect("append"),
            Appended::Dropped("line_over_cap")
        );

        // Day-file over cap (> 32 MiB).
        let day_dir = tempfile::tempdir().expect("tempdir");
        let day_store_dir = day_dir.path().join("heldout/caller-records/gitpulse");
        std::fs::create_dir_all(&day_store_dir).expect("mkdir");
        let day_file = day_store_dir.join("2026-10-06.jsonl");
        let f = std::fs::File::create(&day_file).expect("create day file");
        f.set_len(caps.day_file_over_cap.existing_bytes)
            .expect("truncate day file");
        drop(f);
        let day_store = Store::new(day_store_dir).expect("heldout store");
        let day_line = vec![b'b'; caps.day_file_over_cap.append_bytes];
        assert_eq!(
            day_store.append("2026-10-06", &day_line).expect("append"),
            Appended::Dropped("day_file_over_cap")
        );

        // Every regular file directly in the folder counts, as in the Go writer.
        let counted = tempfile::tempdir().expect("tempdir");
        for file in &caps.store_accounting.files {
            let path = counted.path().join(&file.path);
            std::fs::create_dir_all(path.parent().expect("parent")).expect("mkdir");
            std::fs::File::create(&path)
                .expect("create")
                .set_len(file.bytes)
                .expect("set_len");
        }
        assert_eq!(
            dc_lappi::record::scan_store(counted.path()).expect("scan"),
            caps.store_accounting.counted_bytes
        );

        // Store over cap (> 256 MiB).
        let store_dir_tmp = tempfile::tempdir().expect("tempdir");
        let store_path = store_dir_tmp.path().join("heldout/caller-records/gitpulse");
        std::fs::create_dir_all(&store_path).expect("mkdir");
        let prev_file = store_path.join("2026-10-05.jsonl");
        let f = std::fs::File::create(&prev_file).expect("create prev file");
        f.set_len(caps.store_over_cap.existing_bytes)
            .expect("truncate prev file");
        drop(f);
        let store = Store::new(store_path).expect("heldout store");
        let store_line = vec![b'c'; caps.store_over_cap.append_bytes];
        assert_eq!(
            store.append("2026-10-06", &store_line).expect("append"),
            Appended::Dropped("store_over_cap")
        );
    }
}

#[test]
fn rust_lappi_unified_task_registry_and_pr_triage_vectors_match() {
    let tasks_schema: TasksSchema =
        serde_json::from_str(TASKS_SCHEMA_JSON).expect("valid tasks schema");
    let golden: GoldenBundle = serde_json::from_str(GOLDEN_JSON).expect("valid golden bundle");

    assert_eq!(tasks_schema.tasks.registry_version, 1);
    assert_eq!(tasks_schema.tasks, golden.task_registry);

    let defect_task = tasks_schema
        .tasks
        .tasks
        .get("code.defect_class")
        .expect("code.defect_class in task registry");
    assert_eq!(defect_task.schema_version, SCHEMA_VERSION);
    assert_eq!(defect_task.clean_option.as_deref(), Some("clean"));

    let triage_task = tasks_schema
        .tasks
        .tasks
        .get("pr.triage.v1")
        .expect("pr.triage.v1 in task registry");
    assert_eq!(triage_task.schema_version, SCHEMA_VERSION);
    assert_eq!(triage_task.pass_option.as_deref(), Some("pass"));
    assert_eq!(triage_task.escalate_option.as_deref(), Some("escalate"));
    assert_eq!(triage_task.slots.len(), 1);
    assert_eq!(triage_task.slots[0].name, "triage_decision");

    assert!(!golden.pr_triage_vectors.request_vectors.is_empty());
    for vec in &golden.pr_triage_vectors.request_vectors {
        assert_eq!(
            vec.expected_request["task"].as_str(),
            Some("pr.triage.v1"),
            "request vector {} task mismatch",
            vec.name
        );
        assert_eq!(
            vec.expected_request["context_len"].as_u64(),
            Some(vec.context_utf8.len() as u64),
            "request vector {} context_len mismatch",
            vec.name
        );
        assert_eq!(
            vec.expected_request["question"].as_str(),
            Some(triage_task.question.as_str()),
            "request vector {} question mismatch",
            vec.name
        );
    }

    let pr_triage_schema: serde_json::Value =
        serde_json::from_str(PR_TRIAGE_SCHEMA_JSON).expect("valid pr-triage.v1 schema");
    assert_eq!(
        pr_triage_schema["x-lappi-pr-triage"]["task"].as_str(),
        Some(dc_lappi::PR_TRIAGE_TASK)
    );

    let commit_task = tasks_schema
        .tasks
        .tasks
        .get("gitpulse.commit_type")
        .expect("gitpulse.commit_type in task registry");
    assert_eq!(commit_task.schema_version, SCHEMA_VERSION);
    assert_eq!(commit_task.slots.len(), 1);
    assert_eq!(commit_task.slots[0].name, dc_lappi::COMMIT_TYPE_SLOT);

    assert!(!golden.pr_triage_vectors.reply_vectors.is_empty());
    let pr_slots = dc_lappi::pr_triage_slots();
    for vec in &golden.pr_triage_vectors.reply_vectors {
        let outcome = client::parse_reply_for_slots(vec.raw_reply.as_bytes(), &pr_slots);
        let parsed = dc_lappi::parse_pr_triage_result(&outcome);
        assert_eq!(
            parsed.reading, vec.expected_outcome,
            "pr.triage reply vector {}: reading mismatch",
            vec.name
        );
        assert_eq!(
            parsed.pass, vec.expected_pass,
            "pr.triage reply vector {}: pass mismatch",
            vec.name
        );
        assert_eq!(
            parsed.escalate, vec.expected_escalate,
            "pr.triage reply vector {}: escalate mismatch",
            vec.name
        );
        assert_eq!(
            parsed.decision, vec.expected_decision,
            "pr.triage reply vector {}: decision mismatch",
            vec.name
        );
    }

    assert!(!golden.pr_triage_vectors.caller_record_vectors.is_empty());
    #[cfg(unix)]
    if !record::collect_forced_off() {
        let rec_dir = tempfile::tempdir().expect("tempdir");
        let rec_store = Store::new(rec_dir.path().join("heldout/caller-records/gitpulse"))
            .expect("heldout store");
        for vec in &golden.pr_triage_vectors.caller_record_vectors {
            let line = serde_json::to_vec(&vec.record).expect("serialize caller record");
            assert_eq!(
                rec_store.append("2026-10-06", &line).expect("append"),
                Appended::Written,
                "caller record vector {} was not written",
                vec.name
            );
        }
    }
}
