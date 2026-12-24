// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Canonical Rust client for the Lappi Unix-socket decision protocol and
//! held-out JSONL caller-record store (`DevCouncil/protocols/lappi/`).
//!
//! This crate is pure Rust with no GUI, Tauri, or async-runtime dependencies so
//! both desktop and headless binaries can consume it directly.

pub mod client;
pub mod deadline;
pub mod record;
pub mod request;

pub use client::{
    ask, ask_for_slots, parse_reply, parse_reply_for_slots, socket_path, NotAskedReason, Outcome,
    UnavailableReason, MAX_PAYLOAD_BYTES, SCHEMA_VERSION, SOCKET_ENV, SOCKET_RELATIVE_TO_HOME,
};
pub use record::{
    collect_forced_off, is_day, new_record_id, Appended, Store, StoreStatus,
    ADMISSION_NOT_ADMITTED, COLLECT_ENV, HELD_OUT_MARKERS, MAX_DAY_FILE_BYTES, MAX_RECORD_BYTES,
    MAX_STORE_BYTES, RECORD, RECORD_VERSION, STOPPED_DAY_FILE_OVER_CAP, STOPPED_NOT_A_PLAIN_FILE,
    STOPPED_NOT_OUR_FILE, STOPPED_SHORT_WRITE, STOPPED_STORE_OVER_CAP, STOPPED_TOO_MANY_FILES,
    STORE_FILE_EXTENSION, STORE_RELATIVE_TO_HOME,
};
pub use request::{
    ask_pr_triage, build_pr_triage_context, commit_type_request, commit_type_slots,
    defect_class_request, defect_class_slots, parse_pr_triage_result, pr_triage_request,
    pr_triage_slots, PrTriageInput, PrTriageOutcome, SlotSpec, SlotType, COMMIT_TYPE_OPTIONS,
    COMMIT_TYPE_QUESTION, COMMIT_TYPE_SLOT, COMMIT_TYPE_TASK, DEFECT_CLASS_CLEAN,
    DEFECT_CLASS_OPTIONS, DEFECT_CLASS_QUESTION, DEFECT_CLASS_SLOT, DEFECT_CLASS_TASK,
    DEFECT_SPAN_SLOT, PR_TRIAGE_DECISION_ESCALATE, PR_TRIAGE_DECISION_OPTIONS,
    PR_TRIAGE_DECISION_PASS, PR_TRIAGE_DECISION_SLOT, PR_TRIAGE_QUESTION, PR_TRIAGE_SCHEMA_VERSION,
    PR_TRIAGE_TASK,
};
