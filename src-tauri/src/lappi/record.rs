// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Caller records: `lappi.caller_record` version 1, written locally and never sent.
//!
//! `docs/caller-contract.md` §5 in Lappi-decision is the contract, and its
//! checker is `qd_runtime::caller_record::validate_line`; nothing here is
//! trusted to have matched it except by the tests that run that checker. The
//! human's rule for this data is "Synthetic only": these records are not
//! training or eval data, so every line says `admission: "not_admitted"`, the
//! store sits under a `heldout` path segment that `qd-train` refuses by path,
//! and nothing here copies, uploads or sends a record anywhere.
//!
//! What goes in is structure, not content: the classifier's counts, the type
//! GitPulse chose, what Lappi said, and later the final message's parsed type,
//! scope and breaking flag. No patch text, no file names, no message text.
//! Every string still passes [`crate::ledger::redact::text`] before it is
//! written.

use std::collections::VecDeque;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde::Serialize;
use serde_json::{Map, Value};

use super::client::Outcome;
use super::pr_triage::{
    PrTriageCollisionSummary, PrTriageDiffScope, PrTriageImpactSummary,
    PrTriageStackConflictSummary,
};
use super::request::{APP, COMMIT_TYPE_TASK, PR_TRIAGE_TASK};
use crate::ai::commit_brief::{self, CommitDraft};
use crate::github::{PrMergeMethod, PrReviewVerdict};

pub const RECORD: &str = "lappi.caller_record";
pub const RECORD_VERSION: u64 = 1;
/// The only legal value under version 1.
pub const ADMISSION_NOT_ADMITTED: &str = "not_admitted";
/// The redactor every string passes, named in each line's `redaction.policy`.
pub const REDACTION_POLICY: &str = "gitpulse.ledger.redact";
/// Default decision point for commit-type classification (`gitpulse.commit_type`).
pub const DECISION_POINT: &str = COMMIT_TYPE_TASK;
/// Decision point for local pull request triage (`gitpulse.pr_triage`).
pub const PR_TRIAGE_DECISION_POINT: &str = PR_TRIAGE_TASK;
/// The store, relative to `$HOME`; mirrors `STORE_RELATIVE_TO_HOME` in
/// Lappi-decision `crates/qd-runtime/src/caller_record.rs`. The `heldout`
/// segment is load-bearing: it is what makes `qd-train` refuse the store.
pub const STORE_RELATIVE_TO_HOME: &str = "Library/Application Support/Lappi/heldout/caller-records";
/// Path segments that mark a held-out tree, case-folded (the checker's own).
const HELD_OUT_MARKERS: [&str; 3] = ["heldout", "held_out", "held-out"];
/// One line's cap, newline excluded; mirrors `MAX_RECORD_BYTES` in
/// `caller_record.rs`. A line over it is not written.
pub const MAX_RECORD_BYTES: usize = 64 * 1024;
/// A day's file over this stops recording until the user clears the store.
pub const MAX_DAY_FILE_BYTES: u64 = 32 * 1024 * 1024;
/// The app's store over this stops recording until the user clears it.
pub const MAX_STORE_BYTES: u64 = 256 * 1024 * 1024;
/// More files than this in the store is treated as over the cap rather than
/// walked: the scan is bounded like everything else.
#[cfg(unix)]
const MAX_STORE_FILES: usize = 4096;
/// `LAPPI_COLLECT=0` forces recording off, whatever the setting says.
pub const COLLECT_ENV: &str = "LAPPI_COLLECT";

/// Whether the environment forces recording off.
pub fn collect_forced_off() -> bool {
    std::env::var_os(COLLECT_ENV).is_some_and(|value| value == "0")
}

/// 32 lowercase hex characters from the OS's random source.
#[cfg(unix)]
pub fn new_record_id() -> io::Result<String> {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

#[cfg(not(unix))]
pub fn new_record_id() -> io::Result<String> {
    Err(io::Error::new(
        io::ErrorKind::Unsupported,
        "caller records draw their ids from /dev/urandom, which this platform does not have",
    ))
}

/// Why a record line was not built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BuildError {
    /// Over [`MAX_RECORD_BYTES`].
    TooLarge(usize),
    /// The redactor rewrote the record id, so the line could not be paired.
    IdRewritten,
    Serialize(String),
}

impl std::fmt::Display for BuildError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooLarge(got) => write!(
                f,
                "the record is {got} bytes, over the {MAX_RECORD_BYTES}-byte line cap"
            ),
            Self::IdRewritten => f.write_str("the redactor rewrote the record id"),
            Self::Serialize(error) => write!(f, "the record could not be serialised: {error}"),
        }
    }
}

#[derive(Serialize)]
struct Envelope<'a, B: Serialize> {
    record: &'static str,
    record_version: u64,
    kind: &'static str,
    record_id: &'a str,
    app: &'static str,
    app_version: &'static str,
    decision_point: &'static str,
    created_at: &'a str,
    admission: &'static str,
    #[serde(flatten)]
    body: B,
}

#[derive(Serialize)]
struct DecisionBody<'a> {
    facts: Facts,
    app_choice: AppChoice,
    lappi: LappiBlock<'a>,
}

#[derive(Serialize)]
struct OutcomeBody {
    observed: Observed,
}

#[derive(Serialize)]
struct Facts {
    files: usize,
    roles: Roles,
    kinds: Kinds,
    unparsed: usize,
    binary: usize,
    mode_only: usize,
    style_only: usize,
    additions: u64,
    deletions: u64,
    patch_truncated: bool,
    repo_conventional: bool,
}

#[derive(Serialize)]
struct Roles {
    source: usize,
    test: usize,
    ci: usize,
    deps: usize,
    build: usize,
    docs: usize,
}

#[derive(Serialize)]
struct Kinds {
    added: usize,
    modified: usize,
    deleted: usize,
    renamed: usize,
    copied: usize,
}

#[derive(Serialize)]
struct AppChoice {
    /// The classifier's type: what GitPulse chose on its own.
    #[serde(rename = "type")]
    kind: Option<&'static str>,
    high_confidence: bool,
    /// The type Lappi's answer pre-selected in the draft, if one was admitted.
    prefilled: Option<&'static str>,
}

#[derive(Serialize)]
struct LappiBlock<'a> {
    asked: bool,
    task: Option<&'static str>,
    reading: &'static str,
    kind: Option<&'a str>,
    backend: Option<&'a str>,
    slots: Option<&'a Map<String, Value>>,
    latency_ms: Option<u64>,
}

#[derive(Serialize)]
struct Observed {
    committed: bool,
    #[serde(rename = "type")]
    kind: Option<String>,
    scope: Option<String>,
    breaking: bool,
    conventional: bool,
}

/// What GitPulse saw, chose and heard at one low-confidence draft.
pub struct DecisionInput<'a> {
    pub record_id: &'a str,
    pub created_at: &'a str,
    pub draft: &'a CommitDraft,
    pub prefilled: Option<&'static str>,
    pub outcome: &'a Outcome,
    pub latency_ms: Option<u64>,
}

/// The decision line, newline excluded.
pub fn decision_line(input: &DecisionInput<'_>) -> Result<Vec<u8>, BuildError> {
    let facts = &input.draft.facts;
    let answer = input.outcome.answer();
    let body = DecisionBody {
        facts: Facts {
            files: facts.files,
            roles: Roles {
                source: facts.source,
                test: facts.tests,
                ci: facts.ci,
                deps: facts.deps,
                build: facts.build,
                docs: facts.docs,
            },
            kinds: Kinds {
                added: facts.added,
                modified: facts.modified,
                deleted: facts.deleted,
                renamed: facts.renamed,
                copied: facts.copied,
            },
            unparsed: facts.unparsed,
            binary: facts.binary,
            mode_only: facts.mode_only,
            style_only: facts.style_only,
            additions: facts.additions,
            deletions: facts.deletions,
            patch_truncated: input.draft.patch_truncated,
            repo_conventional: input.draft.conventional,
        },
        app_choice: AppChoice {
            kind: input.draft.change_type,
            high_confidence: input.draft.high_confidence,
            prefilled: input.prefilled,
        },
        lappi: LappiBlock {
            asked: input.outcome.asked(),
            task: input.outcome.asked().then_some(COMMIT_TYPE_TASK),
            reading: input.outcome.reading(),
            kind: input.outcome.kind(),
            backend: answer.map(|(backend, _)| backend),
            slots: answer.map(|(_, slots)| slots),
            latency_ms: input.outcome.asked().then_some(input.latency_ms).flatten(),
        },
    };
    finish(
        DECISION_POINT,
        "decision",
        input.record_id,
        input.created_at,
        body,
    )
}

#[derive(Serialize)]
struct PrTriageDecisionBody<'a> {
    facts: PrTriageFacts<'a>,
    app_choice: PrTriageAppChoice<'a>,
    lappi: LappiBlock<'a>,
}

#[derive(Serialize)]
struct PrTriageFacts<'a> {
    diff_source: &'a str,
    file_count: u32,
    additions: u32,
    deletions: u32,
    diff_truncated: bool,
    collision_scan_ok: bool,
    overlapping_pr_files: u32,
    repo_overlapping_files: u32,
    worktrees_involved: u32,
    scanned_worktrees: u32,
    stack_scanned_prs: u32,
    stack_conflicting_prs: u32,
    stack_overlapping_files: u32,
    impact_available: bool,
    impact_checked_files: u32,
    impact_skipped_files: u32,
    impact_total_edges: u32,
    impact_total_files: u32,
}

#[derive(Serialize)]
struct PrTriageAppChoice<'a> {
    deterministic_risk: &'a str,
    advisory_label: Option<&'a str>,
    stack_conflict_label: Option<&'a str>,
    reviewer_route_label: Option<&'a str>,
}

#[derive(Serialize)]
struct PrTriageOutcomeBody<'a> {
    observed: PrTriageObserved<'a>,
}

#[derive(Serialize)]
struct PrTriageObserved<'a> {
    action: &'static str,
    verdict: Option<&'static str>,
    merge_method: Option<&'static str>,
    delete_branch: Option<bool>,
    override_preflight: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pr_number: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    duplicate_of: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<&'a str>,
}

/// Structural inputs for one `gitpulse.pr_triage` caller decision record.
///
/// Only counts, booleans, and enum labels are serialized — never raw patch
/// bodies, file contents, or review text.
pub struct PrTriageDecisionInput<'a> {
    pub record_id: &'a str,
    pub created_at: &'a str,
    pub deterministic_risk: &'a str,
    pub advisory_label: Option<&'a str>,
    pub stack_conflict_label: Option<&'a str>,
    pub reviewer_route_label: Option<&'a str>,
    pub diff: &'a PrTriageDiffScope,
    pub collisions: &'a PrTriageCollisionSummary,
    pub stack_conflicts: &'a PrTriageStackConflictSummary,
    pub impact: &'a PrTriageImpactSummary,
    pub outcome: &'a Outcome,
    pub latency_ms: Option<u64>,
}

/// The `gitpulse.pr_triage` decision line, newline excluded.
pub fn pr_triage_decision_line(input: &PrTriageDecisionInput<'_>) -> Result<Vec<u8>, BuildError> {
    let answer = input.outcome.answer();
    let body = PrTriageDecisionBody {
        facts: PrTriageFacts {
            diff_source: &input.diff.source,
            file_count: input.diff.file_count,
            additions: input.diff.additions,
            deletions: input.diff.deletions,
            diff_truncated: input.diff.truncated,
            collision_scan_ok: input.collisions.scan_ok,
            overlapping_pr_files: input.collisions.overlapping_pr_files,
            repo_overlapping_files: input.collisions.repo_overlapping_files,
            worktrees_involved: input.collisions.worktrees_involved,
            scanned_worktrees: input.collisions.scanned_worktrees,
            stack_scanned_prs: input.stack_conflicts.scanned_prs,
            stack_conflicting_prs: input.stack_conflicts.conflicting_prs,
            stack_overlapping_files: input.stack_conflicts.overlapping_files,
            impact_available: input.impact.available,
            impact_checked_files: input.impact.checked_files,
            impact_skipped_files: input.impact.skipped_files,
            impact_total_edges: input.impact.total_impacted_edges,
            impact_total_files: input.impact.total_impacted_files,
        },
        app_choice: PrTriageAppChoice {
            deterministic_risk: input.deterministic_risk,
            advisory_label: input.advisory_label,
            stack_conflict_label: input.stack_conflict_label,
            reviewer_route_label: input.reviewer_route_label,
        },
        lappi: LappiBlock {
            asked: input.outcome.asked(),
            task: input.outcome.asked().then_some(PR_TRIAGE_TASK),
            reading: input.outcome.reading(),
            kind: input.outcome.kind(),
            backend: answer.map(|(backend, _)| backend),
            slots: answer.map(|(_, slots)| slots),
            latency_ms: input.outcome.asked().then_some(input.latency_ms).flatten(),
        },
    };
    finish(
        PR_TRIAGE_DECISION_POINT,
        "decision",
        input.record_id,
        input.created_at,
        body,
    )
}

/// Structural outcome of a triaged pull request after a review, merge, or
/// duplicate-closure action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PrTriageObservedAction {
    Review {
        pr_number: u64,
        verdict: PrReviewVerdict,
    },
    Merge {
        pr_number: u64,
        method: PrMergeMethod,
        delete_branch: bool,
        override_preflight: bool,
    },
    CloseDuplicate {
        pr_number: u64,
        duplicate_of: Option<u64>,
    },
}

/// The `gitpulse.pr_triage` outcome line for a pull request review, merge, or
/// duplicate closure, newline excluded. Omits review body text and all raw
/// patch content.
pub fn pr_triage_outcome_line(
    record_id: &str,
    created_at: &str,
    action: &PrTriageObservedAction,
) -> Result<Vec<u8>, BuildError> {
    let observed = match action {
        PrTriageObservedAction::Review { pr_number, verdict } => PrTriageObserved {
            action: "review",
            verdict: Some(match verdict {
                PrReviewVerdict::Approve => "approve",
                PrReviewVerdict::RequestChanges => "request_changes",
                PrReviewVerdict::Comment => "comment",
            }),
            merge_method: None,
            delete_branch: None,
            override_preflight: None,
            pr_number: Some(*pr_number),
            duplicate_of: None,
            detail: None,
        },
        PrTriageObservedAction::Merge {
            pr_number,
            method,
            delete_branch,
            override_preflight,
        } => PrTriageObserved {
            action: "merge",
            verdict: None,
            merge_method: Some(match method {
                PrMergeMethod::Merge => "merge",
                PrMergeMethod::Squash => "squash",
                PrMergeMethod::Rebase => "rebase",
            }),
            delete_branch: Some(*delete_branch),
            override_preflight: Some(*override_preflight),
            pr_number: Some(*pr_number),
            duplicate_of: None,
            detail: None,
        },
        PrTriageObservedAction::CloseDuplicate {
            pr_number,
            duplicate_of,
        } => PrTriageObserved {
            action: "close_duplicate",
            verdict: None,
            merge_method: None,
            delete_branch: None,
            override_preflight: None,
            pr_number: Some(*pr_number),
            duplicate_of: *duplicate_of,
            detail: None,
        },
    };
    finish(
        PR_TRIAGE_DECISION_POINT,
        "outcome",
        record_id,
        created_at,
        PrTriageOutcomeBody { observed },
    )
}

/// The outcome line for a commit whose final message is `message`.
///
/// Only the message's parsed subject reaches the record: its conventional
/// type when it is one GitPulse knows, its scope, and whether it is marked
/// breaking. The message text itself never does.
pub fn outcome_line(
    record_id: &str,
    created_at: &str,
    message: &str,
) -> Result<Vec<u8>, BuildError> {
    let subject = message.lines().next().unwrap_or("").trim();
    let parsed = commit_brief::split_conventional(subject);
    let observed = match parsed {
        Some(parsed) => {
            let kind = parsed.kind.to_ascii_lowercase();
            Observed {
                committed: true,
                kind: commit_brief::KNOWN_TYPES
                    .contains(&kind.as_str())
                    .then_some(kind),
                scope: parsed.scope.map(|scope| scope.chars().take(64).collect()),
                breaking: parsed.breaking || has_breaking_footer(message),
                conventional: true,
            }
        }
        None => Observed {
            committed: true,
            kind: None,
            scope: None,
            breaking: has_breaking_footer(message),
            conventional: false,
        },
    };
    finish(
        DECISION_POINT,
        "outcome",
        record_id,
        created_at,
        OutcomeBody { observed },
    )
}

/// A `BREAKING CHANGE:` / `BREAKING-CHANGE:` footer, per Conventional Commits.
fn has_breaking_footer(message: &str) -> bool {
    message.lines().skip(1).any(|line| {
        let line = line.trim_start();
        line.starts_with("BREAKING CHANGE:") || line.starts_with("BREAKING-CHANGE:")
    })
}

fn finish<B: Serialize>(
    decision_point: &'static str,
    kind: &'static str,
    record_id: &str,
    created_at: &str,
    body: B,
) -> Result<Vec<u8>, BuildError> {
    let envelope = Envelope {
        record: RECORD,
        record_version: RECORD_VERSION,
        kind,
        record_id,
        app: APP,
        app_version: env!("CARGO_PKG_VERSION"),
        decision_point,
        created_at,
        admission: ADMISSION_NOT_ADMITTED,
        body,
    };
    let mut value = serde_json::to_value(&envelope)
        .map_err(|error| BuildError::Serialize(error.to_string()))?;
    let mut redacted = 0u64;
    redact_strings(&mut value, &mut redacted);
    let Value::Object(object) = &mut value else {
        return Err(BuildError::Serialize("the record is not an object".into()));
    };
    if object.get("record_id").and_then(Value::as_str) != Some(record_id) {
        return Err(BuildError::IdRewritten);
    }
    object.insert(
        "redaction".into(),
        serde_json::json!({ "policy": REDACTION_POLICY, "fields_redacted": redacted }),
    );
    let line =
        serde_json::to_vec(&value).map_err(|error| BuildError::Serialize(error.to_string()))?;
    if line.len() > MAX_RECORD_BYTES {
        return Err(BuildError::TooLarge(line.len()));
    }
    Ok(line)
}

/// Every string in the record, keys included, through the ledger's redactor.
fn redact_strings(value: &mut Value, count: &mut u64) {
    match value {
        Value::String(text) => {
            let clean = crate::ledger::redact::text(text);
            if clean != *text {
                *count += 1;
                *text = clean;
            }
        }
        Value::Array(items) => {
            for item in items {
                redact_strings(item, count);
            }
        }
        Value::Object(map) => {
            let entries = std::mem::take(map);
            for (key, mut item) in entries {
                let clean_key = crate::ledger::redact::text(&key);
                if clean_key != key {
                    *count += 1;
                }
                redact_strings(&mut item, count);
                map.insert(clean_key, item);
            }
        }
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// What one append did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Appended {
    Written,
    /// `LAPPI_COLLECT=0`: nothing was attempted, so nothing was dropped.
    ForcedOff,
    /// Not written, and counted.
    Dropped(&'static str),
}

/// What the store has done this process, for the settings panel.
#[derive(Debug, Clone, Default, Serialize, PartialEq, Eq)]
pub struct StoreStatus {
    pub dir: String,
    pub written: u64,
    pub dropped: u64,
    /// Why recording stopped, once a cap was reached. Stays set until the
    /// user clears the store and GitPulse restarts.
    pub stopped: Option<String>,
    pub last_error: Option<String>,
}

#[derive(Default)]
struct StoreState {
    written: u64,
    dropped: u64,
    stopped: Option<&'static str>,
    #[cfg_attr(not(unix), allow(dead_code))]
    store_bytes: Option<u64>,
    last_error: Option<String>,
    failure_logged: bool,
}

/// One app's record directory and the caps that guard it.
pub struct Store {
    dir: PathBuf,
    state: Mutex<StoreState>,
}

impl Store {
    /// A store at `dir`, which must lie under a held-out path segment: a
    /// record stored anywhere else is exactly how it would leak into training.
    pub fn new(dir: PathBuf) -> Result<Self, String> {
        let held = dir.components().any(|component| match component {
            Component::Normal(segment) => segment.to_str().is_some_and(|segment| {
                HELD_OUT_MARKERS
                    .iter()
                    .any(|marker| segment.eq_ignore_ascii_case(marker))
            }),
            _ => false,
        });
        if !held {
            return Err(format!(
                "{} is not under a held-out path segment ({HELD_OUT_MARKERS:?})",
                dir.display()
            ));
        }
        Ok(Self {
            dir,
            state: Mutex::new(StoreState::default()),
        })
    }

    /// `$HOME/` + [`STORE_RELATIVE_TO_HOME`] + `/gitpulse`, or `None` with no `$HOME`.
    pub fn default_dir() -> Option<PathBuf> {
        let home = std::env::var_os("HOME")?;
        if home.is_empty() {
            return None;
        }
        Some(PathBuf::from(home).join(STORE_RELATIVE_TO_HOME).join(APP))
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    /// Disk-backed pending index for cross-process PR triage decision pairing.
    pub fn pending_index(&self) -> PendingIndex {
        PendingIndex::new(self.dir.clone())
    }

    pub fn status(&self) -> StoreStatus {
        let state = self.lock();
        StoreStatus {
            dir: self.dir.display().to_string(),
            written: state.written,
            dropped: state.dropped,
            stopped: state.stopped.map(str::to_string),
            last_error: state.last_error.clone(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StoreState> {
        self.state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Append one complete line to `<dir>/<day>.jsonl`.
    ///
    /// `O_APPEND | O_CREAT`, file `0600`, directories `0700`, one `write(2)` of
    /// the line and its newline, then `fsync`. Never a read-modify-write. A
    /// failure is returned for the caller to log once; it never changes what
    /// GitPulse decided.
    pub fn append(&self, day: &str, line: &[u8]) -> io::Result<Appended> {
        if collect_forced_off() {
            return Ok(Appended::ForcedOff);
        }
        let mut state = self.lock();
        if state.stopped.is_some() {
            state.dropped += 1;
            return Ok(Appended::Dropped("stopped"));
        }
        if line.len() > MAX_RECORD_BYTES || line.contains(&b'\n') {
            state.dropped += 1;
            return Ok(Appended::Dropped("line_over_cap"));
        }
        if !is_day(day) {
            state.dropped += 1;
            return Ok(Appended::Dropped("bad_day"));
        }
        match self.append_locked(&mut state, day, line) {
            Ok(appended) => {
                if let Appended::Dropped(_) = appended {
                    state.dropped += 1;
                } else {
                    state.written += 1;
                }
                Ok(appended)
            }
            Err(error) => {
                state.dropped += 1;
                state.last_error = Some(error.to_string());
                Err(error)
            }
        }
    }

    /// Whether this is the first failure, so the caller logs exactly once.
    pub fn first_failure(&self) -> bool {
        let mut state = self.lock();
        !std::mem::replace(&mut state.failure_logged, true)
    }

    #[cfg(unix)]
    fn append_locked(
        &self,
        state: &mut StoreState,
        day: &str,
        line: &[u8],
    ) -> io::Result<Appended> {
        use std::fs::{DirBuilder, OpenOptions, Permissions};
        use std::io::Write;
        use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};

        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)?;
        let framed_len = line.len() as u64 + 1;
        let store_bytes = match state.store_bytes {
            Some(bytes) => bytes,
            None => {
                let bytes = scan_store(&self.dir)?;
                state.store_bytes = Some(bytes);
                bytes
            }
        };
        if store_bytes.saturating_add(framed_len) > MAX_STORE_BYTES {
            state.stopped = Some("store_over_cap");
            return Ok(Appended::Dropped("store_over_cap"));
        }
        let path = self.dir.join(format!("{day}.jsonl"));
        let mut file = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(&path)?;
        let metadata = file.metadata()?;
        if metadata.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(Permissions::from_mode(0o600))?;
        }
        if metadata.len().saturating_add(framed_len) > MAX_DAY_FILE_BYTES {
            state.stopped = Some("day_file_over_cap");
            return Ok(Appended::Dropped("day_file_over_cap"));
        }
        let mut framed = Vec::with_capacity(line.len() + 1);
        framed.extend_from_slice(line);
        framed.push(b'\n');
        let wrote = file.write(&framed)?;
        if wrote != framed.len() {
            // A torn line is on disk now; stop rather than add to it.
            state.stopped = Some("short_write");
            return Err(io::Error::new(
                io::ErrorKind::WriteZero,
                format!(
                    "{} took {wrote} of {} bytes; recording stopped",
                    path.display(),
                    framed.len()
                ),
            ));
        }
        file.sync_all()?;
        state.store_bytes = Some(store_bytes.saturating_add(framed_len));
        Ok(Appended::Written)
    }

    #[cfg(not(unix))]
    fn append_locked(
        &self,
        _state: &mut StoreState,
        _day: &str,
        _line: &[u8],
    ) -> io::Result<Appended> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "caller records need Unix file modes, which this platform does not offer",
        ))
    }
}

/// `YYYY-MM-DD`, digits and dashes only, so a day can never name a path.
fn is_day(day: &str) -> bool {
    let bytes = day.as_bytes();
    bytes.len() == 10
        && bytes.iter().enumerate().all(|(i, byte)| match i {
            4 | 7 => *byte == b'-',
            _ => byte.is_ascii_digit(),
        })
}

/// Bytes held by the store's `.jsonl` files. More files than
/// [`MAX_STORE_FILES`] counts as over the cap rather than being walked.
#[cfg(unix)]
fn scan_store(dir: &Path) -> io::Result<u64> {
    let mut total = 0u64;
    for (seen, entry) in std::fs::read_dir(dir)?.enumerate() {
        if seen >= MAX_STORE_FILES {
            return Ok(u64::MAX);
        }
        let entry = entry?;
        let path = entry.path();
        if path.extension().is_some_and(|ext| ext == "jsonl") {
            total = total.saturating_add(entry.metadata()?.len());
        }
    }
    Ok(total)
}

/// Decisions waiting for their commit, keyed by repository.
///
/// Bounded twice: at most [`Pending::CAP`] repositories, and an entry older
/// than [`Pending::TTL`] is gone — a commit hours after a draft is not
/// evidence about that draft. A newer draft in the same repository replaces
/// the older one, which then simply stays unpaired.
pub struct Pending {
    entries: VecDeque<(String, String, Instant)>,
}

impl Pending {
    pub const CAP: usize = 64;
    pub const TTL: Duration = Duration::from_secs(6 * 60 * 60);

    pub const fn new() -> Self {
        Self {
            entries: VecDeque::new(),
        }
    }

    pub fn remember(&mut self, repo: &str, record_id: String, now: Instant) {
        self.expire(now);
        self.entries.retain(|(key, _, _)| key != repo);
        while self.entries.len() >= Self::CAP {
            self.entries.pop_front();
        }
        self.entries.push_back((repo.to_string(), record_id, now));
    }

    pub fn take(&mut self, repo: &str, now: Instant) -> Option<String> {
        self.expire(now);
        let at = self.entries.iter().position(|(key, _, _)| key == repo)?;
        self.entries.remove(at).map(|(_, id, _)| id)
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    fn expire(&mut self, now: Instant) {
        self.entries
            .retain(|(_, _, at)| now.saturating_duration_since(*at) < Self::TTL);
    }
}

impl Default for Pending {
    fn default() -> Self {
        Self::new()
    }
}

/// Current Unix epoch seconds for cross-process pending-index TTL checks.
pub fn now_epoch_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}

#[cfg(unix)]
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq, Eq)]
struct PendingIndexEntry {
    key: String,
    record_id: String,
    recorded_at: u64,
}

#[cfg(unix)]
#[derive(Debug, Clone, Serialize, serde::Deserialize, PartialEq, Eq)]
struct PendingIndexFile {
    version: u32,
    entries: Vec<PendingIndexEntry>,
}

#[cfg(unix)]
impl Default for PendingIndexFile {
    fn default() -> Self {
        Self {
            version: PendingIndex::FORMAT_VERSION,
            entries: Vec::new(),
        }
    }
}

/// Bounded, cross-process disk-backed pending index for PR triage pairing.
///
/// Lives inside the held-out caller-record store directory under a `.json`
/// extension so [`scan_store`] excludes it from `.jsonl` byte accounting.
/// Serializes updates across processes with an advisory lock file and atomic
/// temp-file rename (`0700` directory, `0600` files) so triage in MCP, CLI, or
/// desktop pairs cleanly with a later review, merge, or duplicate closure in
/// any other process.
#[derive(Debug, Clone)]
pub struct PendingIndex {
    dir: PathBuf,
}

impl PendingIndex {
    /// Maximum pending PR triage entries retained across repositories.
    pub const CAP: usize = 256;
    /// Maximum age before a pending PR triage entry expires without pairing.
    pub const TTL: Duration = Duration::from_secs(6 * 60 * 60);
    /// Non-`.jsonl` index filename so `scan_store` excludes it.
    pub const FILENAME: &str = "pr_triage_pending.json";
    #[cfg(unix)]
    const LOCK_FILENAME: &str = "pr_triage_pending.lock";
    #[cfg(unix)]
    const FORMAT_VERSION: u32 = 1;
    #[cfg(unix)]
    const MAX_INDEX_FILE_BYTES: u64 = 1024 * 1024;
    #[cfg(unix)]
    const LOCK_WAIT_BUDGET: Duration = Duration::from_millis(200);
    #[cfg(unix)]
    const LOCK_RETRY_INTERVAL: Duration = Duration::from_millis(5);

    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    pub fn index_path(&self) -> PathBuf {
        self.dir.join(Self::FILENAME)
    }

    #[cfg(unix)]
    fn lock_path(&self) -> PathBuf {
        self.dir.join(Self::LOCK_FILENAME)
    }

    /// Records a single `(key, record_id)` pair in the disk-backed index.
    ///
    /// Returns `Ok(true)` if an existing corrupt index file was reset during
    /// recovery, or `Ok(false)` on a clean update.
    pub fn remember(&self, key: &str, record_id: String, now_epoch_secs: u64) -> io::Result<bool> {
        self.remember_many(&[(key.to_string(), record_id)], now_epoch_secs)
    }

    /// Records a batch of `(key, record_id)` pairs in one locked atomic update.
    ///
    /// Returns `Ok(true)` if an existing corrupt index file was reset during
    /// recovery, or `Ok(false)` on a clean update.
    #[cfg(unix)]
    pub fn remember_many(
        &self,
        items: &[(String, String)],
        now_epoch_secs: u64,
    ) -> io::Result<bool> {
        use std::fs::DirBuilder;
        use std::os::unix::fs::DirBuilderExt;

        if items.is_empty() {
            return Ok(false);
        }
        DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&self.dir)?;
        let _lock = self.acquire_lock()?;
        let (mut index, recovered_corrupt) = self.read_or_default();
        Self::prune_expired(&mut index.entries, now_epoch_secs);
        for (key, record_id) in items {
            index.entries.retain(|entry| entry.key != *key);
            while index.entries.len() >= Self::CAP {
                index.entries.remove(0);
            }
            index.entries.push(PendingIndexEntry {
                key: key.clone(),
                record_id: record_id.clone(),
                recorded_at: now_epoch_secs,
            });
        }
        self.write_atomic(&index)?;
        Ok(recovered_corrupt)
    }

    #[cfg(not(unix))]
    pub fn remember_many(
        &self,
        _items: &[(String, String)],
        _now_epoch_secs: u64,
    ) -> io::Result<bool> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "pending index requires Unix file modes, which this platform does not offer",
        ))
    }

    /// Consumes and returns the pending `record_id` for `key`, if unexpired.
    ///
    /// Returns `Ok(None)` without creating any directory or file when the
    /// index file does not exist on disk. If the index file is corrupt, resets
    /// it to a valid empty index and returns `Err(InvalidData)` so the caller
    /// can log once without failing the PR action.
    #[cfg(unix)]
    pub fn take(&self, key: &str, now_epoch_secs: u64) -> io::Result<Option<String>> {
        let index_path = self.index_path();
        if !index_path.exists() {
            return Ok(None);
        }
        let _lock = self.acquire_lock()?;
        if !index_path.exists() {
            return Ok(None);
        }
        let (mut index, recovered_corrupt) = self.read_or_default();
        if recovered_corrupt {
            // Reset corrupt index so future triage calls start cleanly.
            let _ = self.write_atomic(&PendingIndexFile::default());
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("{} was corrupt and has been reset", index_path.display()),
            ));
        }
        let before_len = index.entries.len();
        Self::prune_expired(&mut index.entries, now_epoch_secs);
        let found = index
            .entries
            .iter()
            .position(|entry| entry.key == key)
            .map(|idx| index.entries.remove(idx).record_id);
        if found.is_some() || index.entries.len() != before_len {
            self.write_atomic(&index)?;
        }
        Ok(found)
    }

    #[cfg(not(unix))]
    pub fn take(&self, _key: &str, _now_epoch_secs: u64) -> io::Result<Option<String>> {
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "pending index requires Unix file modes, which this platform does not offer",
        ))
    }

    #[cfg(unix)]
    fn prune_expired(entries: &mut Vec<PendingIndexEntry>, now_epoch_secs: u64) {
        let ttl_secs = Self::TTL.as_secs();
        entries.retain(|entry| now_epoch_secs.saturating_sub(entry.recorded_at) < ttl_secs);
    }

    #[cfg(unix)]
    fn acquire_lock(&self) -> io::Result<std::fs::File> {
        use std::fs::{OpenOptions, Permissions};
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let lock_path = self.lock_path();
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .open(&lock_path)?;
        let metadata = file.metadata()?;
        if metadata.permissions().mode() & 0o777 != 0o600 {
            file.set_permissions(Permissions::from_mode(0o600))?;
        }

        let deadline = Instant::now() + Self::LOCK_WAIT_BUDGET;
        loop {
            match file.try_lock() {
                Ok(()) => return Ok(file),
                Err(std::fs::TryLockError::WouldBlock) => {
                    if Instant::now() >= deadline {
                        return Err(io::Error::new(
                            io::ErrorKind::WouldBlock,
                            format!(
                                "timed out waiting for pending index lock {}",
                                lock_path.display()
                            ),
                        ));
                    }
                    std::thread::sleep(Self::LOCK_RETRY_INTERVAL);
                }
                Err(std::fs::TryLockError::Error(error)) => return Err(error),
            }
        }
    }

    #[cfg(unix)]
    fn read_or_default(&self) -> (PendingIndexFile, bool) {
        let path = self.index_path();
        let metadata = match std::fs::metadata(&path) {
            Ok(meta) => meta,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return (PendingIndexFile::default(), false);
            }
            Err(_) => return (PendingIndexFile::default(), true),
        };
        if metadata.len() > Self::MAX_INDEX_FILE_BYTES {
            return (PendingIndexFile::default(), true);
        }
        let Ok(bytes) = std::fs::read(&path) else {
            return (PendingIndexFile::default(), true);
        };
        match serde_json::from_slice::<PendingIndexFile>(&bytes) {
            Ok(parsed) if parsed.version == Self::FORMAT_VERSION => (parsed, false),
            _ => (PendingIndexFile::default(), true),
        }
    }

    #[cfg(unix)]
    fn write_atomic(&self, index: &PendingIndexFile) -> io::Result<()> {
        use std::fs::{OpenOptions, Permissions};
        use std::io::Write;
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};

        let bytes = serde_json::to_vec(index)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        let tmp_path = self
            .dir
            .join(format!("{}.{}.tmp", Self::FILENAME, std::process::id()));
        let write_result = (|| -> io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .mode(0o600)
                .open(&tmp_path)?;
            let metadata = file.metadata()?;
            if metadata.permissions().mode() & 0o777 != 0o600 {
                file.set_permissions(Permissions::from_mode(0o600))?;
            }
            file.write_all(&bytes)?;
            file.sync_all()?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(error);
        }
        if let Err(error) = std::fs::rename(&tmp_path, self.index_path()) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(error);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn record_ids_are_32_lowercase_hex_and_survive_the_redactor() {
        let mut seen = std::collections::BTreeSet::new();
        for _ in 0..256 {
            let id = new_record_id().expect("urandom is readable");
            assert_eq!(id.len(), 32);
            assert!(id
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)));
            assert_eq!(
                crate::ledger::redact::text(&id),
                id,
                "redactor rewrote {id}"
            );
            seen.insert(id);
        }
        assert_eq!(seen.len(), 256, "random ids repeated");
    }

    #[test]
    fn pending_pairs_once_bounds_its_size_and_expires() {
        let start = Instant::now();
        let mut pending = Pending::new();
        pending.remember("/repo", "a".repeat(32), start);
        pending.remember("/repo", "b".repeat(32), start);
        assert_eq!(pending.len(), 1, "a newer draft replaces the older one");
        assert_eq!(pending.take("/repo", start), Some("b".repeat(32)));
        assert_eq!(pending.take("/repo", start), None, "paired at most once");

        for i in 0..(Pending::CAP + 10) {
            pending.remember(&format!("/r{i}"), "c".repeat(32), start);
        }
        assert_eq!(pending.len(), Pending::CAP);
        assert_eq!(pending.take("/r0", start), None, "oldest evicted first");

        pending.remember("/late", "d".repeat(32), start);
        assert_eq!(
            pending.take("/late", start + Pending::TTL),
            None,
            "stale expires"
        );
    }

    #[test]
    fn days_cannot_name_a_path() {
        assert!(is_day("2026-10-06"));
        for bad in ["2026-10-6", "../../etc", "2026/10/06", "2026-10-06x", ""] {
            assert!(!is_day(bad), "{bad}");
        }
    }

    #[test]
    fn a_store_outside_a_held_out_segment_is_refused() {
        assert!(Store::new(PathBuf::from("/tmp/caller-records/gitpulse")).is_err());
        assert!(Store::new(PathBuf::from("/tmp/Lappi/heldout/caller-records/gitpulse")).is_ok());
        assert!(Store::default_dir().is_none_or(|dir| Store::new(dir).is_ok()));
    }

    #[cfg(unix)]
    #[test]
    fn pending_index_persists_across_instances_bounds_capacity_expires_and_recovers() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().expect("tempdir");
        let store_dir = dir.path().join("heldout/caller-records/gitpulse");

        // Taking from a non-existent store creates no directory or files.
        let reader = PendingIndex::new(store_dir.clone());
        assert_eq!(reader.take("/repo#1", 1_000).expect("take missing"), None);
        assert!(!store_dir.exists(), "take must not create store dir");

        // Write from one instance, consume from a fresh instance.
        let writer = PendingIndex::new(store_dir.clone());
        assert!(!writer
            .remember("/repo#42", "a".repeat(32), 1_000)
            .expect("remember"));
        assert!(!writer
            .remember("/repo#42", "b".repeat(32), 1_010)
            .expect("replace"));
        assert_eq!(
            std::fs::metadata(&store_dir)
                .expect("dir meta")
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        assert_eq!(
            std::fs::metadata(writer.index_path())
                .expect("index meta")
                .permissions()
                .mode()
                & 0o777,
            0o600
        );
        assert_eq!(
            scan_store(&store_dir).expect("scan_store"),
            0,
            "pending index files must not count toward .jsonl bytes"
        );

        let fresh = PendingIndex::new(store_dir.clone());
        assert_eq!(
            fresh.take("/repo#42", 1_020).expect("take"),
            Some("b".repeat(32))
        );
        assert_eq!(fresh.take("/repo#42", 1_020).expect("consume once"), None);

        // Capacity >= 256 with FIFO eviction.
        const { assert!(PendingIndex::CAP >= 256) };
        let batch: Vec<(String, String)> = (0..(PendingIndex::CAP + 10))
            .map(|i| (format!("/repo#{i}"), format!("{i:032x}")))
            .collect();
        assert!(!writer.remember_many(&batch, 2_000).expect("remember_many"));
        assert_eq!(fresh.take("/repo#0", 2_010).expect("evicted"), None);
        assert_eq!(
            fresh.take("/repo#10", 2_010).expect("oldest retained"),
            Some(format!("{:032x}", 10))
        );

        // 6-hour TTL expiration.
        assert!(!writer
            .remember("/repo#999", "c".repeat(32), 5_000)
            .expect("remember expiring"));
        assert_eq!(
            fresh
                .take("/repo#999", 5_000 + PendingIndex::TTL.as_secs())
                .expect("expired"),
            None
        );

        // Corrupt index recovery: take resets and returns Err(InvalidData), next remember succeeds.
        std::fs::write(writer.index_path(), b"{not-json").expect("corrupt index");
        let err = fresh
            .take("/repo#11", 2_020)
            .expect_err("corrupt index reports error");
        assert_eq!(err.kind(), io::ErrorKind::InvalidData);
        // After take reset, index is valid JSON again.
        assert_eq!(
            fresh.take("/repo#11", 2_020).expect("post-reset take"),
            None
        );

        // Corrupt again before remember: remember recovers and writes valid index.
        std::fs::write(writer.index_path(), b"corrupt!!!").expect("corrupt index 2");
        assert!(
            writer
                .remember("/repo#500", "d".repeat(32), 6_000)
                .expect("recover on remember"),
            "should report corrupt recovery"
        );
        assert_eq!(
            fresh.take("/repo#500", 6_001).expect("read recovered"),
            Some("d".repeat(32))
        );
    }

    #[test]
    fn pr_triage_close_duplicate_outcome_line_serializes_without_raw_text() {
        let line = pr_triage_outcome_line(
            &"f".repeat(32),
            "2026-10-06T12:00:00Z",
            &PrTriageObservedAction::CloseDuplicate {
                pr_number: 18,
                duplicate_of: Some(7),
            },
        )
        .expect("close_duplicate outcome line");
        let parsed: Value = serde_json::from_slice(&line).expect("valid json");
        assert_eq!(parsed["record"], RECORD);
        assert_eq!(parsed["record_version"], RECORD_VERSION);
        assert_eq!(parsed["kind"], "outcome");
        assert_eq!(parsed["decision_point"], PR_TRIAGE_DECISION_POINT);
        assert_eq!(parsed["admission"], ADMISSION_NOT_ADMITTED);
        assert_eq!(parsed["observed"]["action"], "close_duplicate");
        assert_eq!(parsed["observed"]["pr_number"], 18);
        assert_eq!(parsed["observed"]["duplicate_of"], 7);
        assert!(parsed["observed"]["detail"].is_null());
    }
}
