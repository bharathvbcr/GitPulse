// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Secret scan of what the next commit would add, and the commit gate on it.
//!
//! Reads the index against `HEAD` the way `git commit` will record it: the
//! added lines of every text file, and the whole staged blob of every file git
//! calls binary (its bytes are not in the patch). Removed lines are not read —
//! they are already in history, and stopping a commit that deletes a key would
//! only keep the key around longer.
//!
//! Fails closed. A git command that fails, times out or overflows its output
//! cap, a patch the parser cannot account for line by line, and a blob that
//! could not be read all refuse the commit with the reason. Only a person, in
//! the commit view, can let a refused commit through ([`Policy::HumanOverride`]),
//! and only past the findings that refusal showed.

use super::{
    note_scan_completed, pair_sections, parse_patch, parse_raw, BlobLines, Paired, RawEntry,
    SkipReason, Tally, ENGINE,
};
use crate::engine::git_cli::{git, git_observed, git_with_stdin};
use crate::engine::process::{
    OutputStream, ProcessObserver, DEFAULT_TIMEOUT, MAX_DRAINED_OUTPUT_BYTES,
};
use crate::ipc_error::{CommandError, IpcErrorKind};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::time::Instant;

/// Largest staged binary blob read in the one shared `cat-file --batch`.
/// Larger blobs are streamed one at a time instead.
pub const BATCH_BLOB_BYTES: u64 = 8 * 1024 * 1024;
/// Bytes of binary blobs read in the shared batch. Kept under the runner's
/// 64 MiB output cap so the batch itself cannot overflow; blobs past it are
/// streamed.
pub const BATCH_BUDGET_BYTES: u64 = 48 * 1024 * 1024;
/// Bytes of binary blobs streamed per scan, never held in memory: at the
/// engine's ~26 MB/s measured on a loaded host, about ten seconds. A blob
/// past what is left is skipped, and the skip refuses the commit like a
/// finding does.
pub const STREAM_BUDGET_BYTES: u64 = 256 * 1024 * 1024;
// One streamed blob's cap is its size plus one, so the whole budget must fit
// what the runner lets a draining read declare.
const _: () = assert!(STREAM_BUDGET_BYTES < MAX_DRAINED_OUTPUT_BYTES as u64);

/// Options every diff here runs with, so a user's diff configuration cannot
/// change what the scan reads: no external diff driver, no textconv filter,
/// no colour codes, no nested submodule diff (`diff.submodule=diff` would add
/// sections no listing entry names), renames detected the same way in both
/// listings.
const DIFF_OPTIONS: [&str; 5] = [
    "--no-ext-diff",
    "--no-textconv",
    "--no-color",
    "--submodule=short",
    "-M",
];

/// A scan that could not reach a verdict. Fixed wording: git's own stderr can
/// quote file contents, so none of it is forwarded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ScanFailure(pub String);

/// A completed scan of the staged changes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StagedScan {
    pub tally: Tally,
    pub duration_ms: u64,
}

fn diff_args<'a>(what: &'a str, extra: &[&'a str], pathspec: &'a [String]) -> Vec<&'a str> {
    let mut args = vec!["diff"];
    args.extend_from_slice(&DIFF_OPTIONS);
    args.extend_from_slice(extra);
    args.push(what);
    if !pathspec.is_empty() {
        args.push("--");
        args.extend(pathspec.iter().map(String::as_str));
    }
    args
}

/// Scan a commit or tag message line by line, reported under `label`.
pub(super) fn scan_message(label: &str, message: &[u8], tally: &mut Tally) {
    for (index, line) in message.split(|b| *b == b'\n').enumerate() {
        let line_no = u32::try_from(index + 1).unwrap_or(u32::MAX);
        tally.scan_line(label, line_no, line);
    }
}

/// Scan what the next commit would add, limited to `pathspec` when it is not
/// empty. Pass the exact pathspec strings the commit itself is given, so the
/// scan and the commit cannot select different files.
pub fn scan_staged(repo: &Path, pathspec: &[String]) -> Result<StagedScan, ScanFailure> {
    scan_diff(repo, "--cached", pathspec)
}

/// Scan what one `git diff` adds. `what` is the argument that says which:
/// `--cached`, or a revision range.
pub(super) fn scan_diff(
    repo: &Path,
    what: &str,
    pathspec: &[String],
) -> Result<StagedScan, ScanFailure> {
    let started = Instant::now();
    let mut tally = Tally::default();
    scan_diff_into(repo, what, pathspec, &mut tally)?;
    Ok(StagedScan {
        tally,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

/// [`scan_diff`] adding to `tally`, so that what was found before a failure is
/// still there for the caller.
pub(super) fn scan_diff_into(
    repo: &Path,
    what: &str,
    pathspec: &[String],
    tally: &mut Tally,
) -> Result<(), ScanFailure> {
    let raw = git(
        repo,
        &diff_args(what, &["--raw", "-z", "--no-abbrev"], pathspec),
    )
    .map_err(|_| ScanFailure("git could not list the staged changes".into()))?;
    let entries = parse_raw(&raw).ok_or_else(|| {
        ScanFailure("the staged-change listing was not in the expected form".into())
    })?;
    let patch = git(repo, &diff_args(what, &["-p", "-U0"], pathspec))
        .map_err(|_| ScanFailure("git could not produce the staged diff".into()))?;
    let sections = parse_patch(&patch).map_err(|e| ScanFailure(e.describe().into()))?;
    // Both listings come from one diff queue; `pair_sections` is the one place
    // they are matched, and refuses what it cannot explain.
    let pairs = pair_sections(&sections, &entries).map_err(|m| ScanFailure(m.describe()))?;

    let mut blobs: Vec<&RawEntry> = Vec::new();
    for Paired {
        section,
        entry,
        removed_half,
    } in pairs
    {
        if section.binary {
            // A removed binary is history, and `entry` names the blob that
            // replaced it.
            if !removed_half && entry.has_blob() {
                blobs.push(entry);
            }
            continue;
        }
        if section.added.is_empty() {
            continue;
        }
        tally.inputs_scanned += 1;
        for (line_no, range) in &section.added {
            tally.scan_line(&entry.path, *line_no, &patch[range.clone()]);
        }
    }
    if !blobs.is_empty() {
        scan_blobs(repo, &blobs, tally)?;
    }
    note_scan_completed();
    Ok(())
}

/// What the revision range `range` changes, as git lists it.
#[cfg(feature = "gui")]
pub(crate) fn changed_entries(repo: &Path, range: &str) -> Result<Vec<RawEntry>, ScanFailure> {
    let raw = git(
        repo,
        &diff_args(range, &["--raw", "-z", "--no-abbrev"], &[]),
    )
    .map_err(|_| ScanFailure("git could not list the changed files".into()))?;
    parse_raw(&raw)
        .ok_or_else(|| ScanFailure("the list of changed files was not in the expected form".into()))
}

/// Scan everything a reader of `range` could be shown, and not only what it
/// adds: the whole patch, removed and context lines included, and the whole
/// new content of each file in `entries`.
#[cfg(feature = "gui")]
pub(crate) fn scan_whole_change(
    repo: &Path,
    range: &str,
    entries: &[RawEntry],
    tally: &mut Tally,
) -> Result<(), ScanFailure> {
    let patch = git(repo, &diff_args(range, &["-p"], &[]))
        .map_err(|_| ScanFailure("git could not produce the diff".into()))?;
    tally.scan_blob("the diff", &patch);
    let blobs: Vec<&RawEntry> = entries.iter().filter(|entry| entry.has_blob()).collect();
    if !blobs.is_empty() {
        scan_blobs(repo, &blobs, tally)?;
    }
    note_scan_completed();
    Ok(())
}

/// Read and scan staged binary blobs by object id, within the per-blob cap
/// and the scan's budget. Every blob left unread is a typed skip.
pub(super) fn scan_blobs(
    repo: &Path,
    blobs: &[&RawEntry],
    tally: &mut Tally,
) -> Result<(), ScanFailure> {
    let mut request = Vec::new();
    for entry in blobs {
        request.extend_from_slice(entry.dst_oid.as_bytes());
        request.push(b'\n');
    }
    let checked = git_with_stdin(repo, &["cat-file", "--batch-check"], &request)
        .map_err(|_| ScanFailure("git could not size the staged binary files".into()))?;
    let lines: Vec<&[u8]> = checked
        .split(|b| *b == b'\n')
        .filter(|l| !l.is_empty())
        .collect();
    if lines.len() != blobs.len() {
        return Err(ScanFailure(
            "git sized a different number of staged binary files than were asked for".into(),
        ));
    }
    let mut wanted: Vec<&RawEntry> = Vec::new();
    let mut streamed: Vec<(&RawEntry, u64)> = Vec::new();
    let mut batch_left = BATCH_BUDGET_BYTES;
    let mut stream_left = STREAM_BUDGET_BYTES;
    for (entry, line) in blobs.iter().zip(lines) {
        let text = String::from_utf8_lossy(line);
        let mut parts = text.split(' ');
        let (Some(oid), Some(kind), Some(size)) = (parts.next(), parts.next(), parts.next()) else {
            tally.skip(&entry.path, SkipReason::Unreadable, None);
            continue;
        };
        let size: Option<u64> = size.parse().ok();
        match (oid == entry.dst_oid, kind, size) {
            (true, "blob", Some(size)) if size <= BATCH_BLOB_BYTES && size <= batch_left => {
                batch_left -= size;
                wanted.push(entry);
            }
            (true, "blob", Some(size)) if size <= stream_left => {
                stream_left -= size;
                streamed.push((entry, size));
            }
            (true, "blob", Some(size)) if size > STREAM_BUDGET_BYTES => {
                tally.skip(&entry.path, SkipReason::Oversized, Some(size));
            }
            (true, "blob", Some(size)) => {
                tally.skip(&entry.path, SkipReason::BudgetExhausted, Some(size));
            }
            _ => tally.skip(&entry.path, SkipReason::Unreadable, size),
        }
    }
    for (entry, size) in streamed {
        stream_blob(repo, entry, size, tally);
    }
    if wanted.is_empty() {
        return Ok(());
    }
    let mut request = Vec::new();
    for entry in &wanted {
        request.extend_from_slice(entry.dst_oid.as_bytes());
        request.push(b'\n');
    }
    let out = git_with_stdin(repo, &["cat-file", "--batch"], &request)
        .map_err(|_| ScanFailure("git could not read the staged binary files".into()))?;
    let mut at = 0usize;
    for entry in wanted {
        let Some(header_end) = out[at..].iter().position(|b| *b == b'\n').map(|n| at + n) else {
            return Err(ScanFailure(
                "git returned fewer staged binary files than asked for".into(),
            ));
        };
        let header = String::from_utf8_lossy(&out[at..header_end]);
        let size: Option<usize> = header.rsplit(' ').next().and_then(|s| s.parse().ok());
        let body_start = header_end + 1;
        match size {
            Some(size) if header.starts_with(&entry.dst_oid) && body_start + size <= out.len() => {
                tally.scan_blob(&entry.path, &out[body_start..body_start + size]);
                // The body is followed by one newline.
                at = body_start + size + 1;
            }
            _ => {
                return Err(ScanFailure(
                    "git returned a staged binary file in an unexpected form".into(),
                ));
            }
        }
    }
    Ok(())
}

/// Feeds a streamed blob's bytes to the line splitter as git writes them, so
/// the run keeps none of them.
struct StreamedBlob<'a> {
    lines: BlobLines<'a>,
    read: u64,
}

impl ProcessObserver for StreamedBlob<'_> {
    fn output(&mut self, stream: OutputStream, bytes: &[u8]) {
        if matches!(stream, OutputStream::Stdout) {
            self.read += bytes.len() as u64;
            self.lines.feed(bytes);
        }
    }

    fn drains_stdout(&self) -> bool {
        true
    }
}

/// Scan one staged blob of `size` bytes as `git cat-file blob` writes it.
/// Anything short of the whole blob, read to a clean exit, is a skip: the
/// lines that did arrive are still scanned and their hits kept, but the blob
/// does not count as covered.
fn stream_blob(repo: &Path, entry: &RawEntry, size: u64, tally: &mut Tally) {
    // One byte over the declared size, so a stream longer than git said is
    // seen as such rather than cut to fit.
    let cap = usize::try_from(size)
        .unwrap_or(usize::MAX)
        .saturating_add(1);
    let mut blob = StreamedBlob {
        lines: BlobLines::new(tally, &entry.path),
        read: 0,
    };
    let run = git_observed(
        repo,
        &["cat-file", "blob", &entry.dst_oid],
        DEFAULT_TIMEOUT,
        cap,
        &mut blob,
    );
    let read = blob.read;
    blob.lines.finish();
    let whole = matches!(&run, Ok(run) if run.success && run.incomplete.is_none()) && read == size;
    if !whole {
        tally.skip(&entry.path, SkipReason::Unreadable, Some(size));
    }
}

/// Who may let a refused commit through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Policy {
    /// Scan, and refuse on any finding, skip or failed scan.
    Enforce,
    /// A person saw these findings in a refusal and chose to go on anyway.
    /// The scan runs again, and refuses again when it finds anything they
    /// were not shown. Reachable only from the button under that refusal: no
    /// MCP tool or agent path constructs it.
    HumanOverride(ShownFindings),
}

/// What a refusal shows: the part of its detail an override hands back.
/// Shapes, redacted paths and lines, never a value. A field the caller left
/// out is empty, which approves less, never more.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ShownFindings {
    pub hits: Vec<ShownHit>,
    pub hits_total: u64,
    pub skipped: Vec<ShownSkip>,
    pub skipped_total: u64,
    /// Why the scan reached no verdict, when it did not.
    pub failure: Option<String>,
}

/// One line that looks like a credential, as a refusal lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShownHit {
    pub rule: String,
    pub path: String,
    pub line: u32,
}

/// One unread input, as a refusal lists it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShownSkip {
    pub path: String,
    pub reason: SkipReason,
    pub bytes: Option<u64>,
}

impl ShownFindings {
    fn of(tally: &Tally, failure: Option<&ScanFailure>) -> Self {
        Self {
            hits: tally
                .hits
                .iter()
                .map(|hit| ShownHit {
                    rule: hit.rule.to_string(),
                    path: shown(&hit.path),
                    line: hit.line,
                })
                .collect(),
            hits_total: tally.hits_total,
            skipped: tally
                .skipped
                .iter()
                .map(|skip| ShownSkip {
                    path: shown(&skip.path),
                    reason: skip.reason,
                    bytes: skip.bytes,
                })
                .collect(),
            skipped_total: tally.skipped_total,
            failure: failure.map(|failure| failure.0.clone()),
        }
    }

    /// Whether a person shown `self` was shown everything in `now`. Fewer
    /// findings than they saw are covered; one they did not see is not.
    ///
    /// Two things are matched loosely, because an exact match could refuse
    /// every override: where a scan runs out of time moves from run to run,
    /// and a scan that failed again showed nothing the first time either.
    pub(super) fn covers(&self, now: &Self) -> bool {
        if now.failure.is_some() {
            return self.failure.is_some();
        }
        let out_of_time = |skip: &ShownSkip| skip.reason == SkipReason::TimeLimit;
        let ran_out = self.skipped.iter().any(out_of_time);
        now.hits_total <= self.hits_total
            && now.hits.iter().all(|hit| self.hits.contains(hit))
            && (ran_out || now.skipped_total <= self.skipped_total)
            && now
                .skipped
                .iter()
                .all(|skip| (ran_out && out_of_time(skip)) || self.skipped.contains(skip))
    }
}

/// Refuse a scan that is not clean, unless a person was shown all it found.
pub(super) fn refuse_unless_shown(
    gate: Gate,
    policy: &Policy,
    tally: Option<&Tally>,
    failure: Option<&ScanFailure>,
) -> Result<(), CommandError> {
    let refused = refusal(gate, tally, failure);
    let Policy::HumanOverride(approved) = policy else {
        return Err(refused);
    };
    let empty = Tally::default();
    if approved.covers(&ShownFindings::of(tally.unwrap_or(&empty), failure)) {
        log::warn!(
            target: "leak_scan",
            "{} proceeds past the secret scan on a person's explicit override",
            gate.wording().name
        );
        return Ok(());
    }
    Err(refused.map_message(|text| {
        format!("The secret scan now finds something you were not shown. Check it again.\n{text}")
    }))
}

/// Rows named in the refusal's text; the detail carries the full lists.
const NAMED_IN_MESSAGE: usize = 5;

/// The commit gate. `Ok` means the staged changes, and `message` when the
/// commit is given one, were scanned and are clean, or hold only what a person
/// was shown and let through.
pub fn guard_commit_with_message(
    repo: &Path,
    pathspec: &[String],
    message: Option<&str>,
    policy: Policy,
) -> Result<(), CommandError> {
    let scan = scan_staged(repo, pathspec).map(|mut scan| {
        if let Some(message) = message {
            scan_message("commit message", message.as_bytes(), &mut scan.tally);
        }
        scan
    });
    match scan {
        Ok(scan) if scan.tally.is_clean() => {
            log::info!(
                target: "leak_scan",
                "staged changes scanned clean by {ENGINE}: {} inputs, {} lines, {} bytes in {} ms",
                scan.tally.inputs_scanned,
                scan.tally.lines_scanned,
                scan.tally.bytes_scanned,
                scan.duration_ms
            );
            Ok(())
        }
        Ok(scan) => refuse_unless_shown(Gate::Commit, &policy, Some(&scan.tally), None),
        Err(failure) => refuse_unless_shown(Gate::Commit, &policy, None, Some(&failure)),
    }
}

/// The annotated tag gate. `Ok` means `message` was scanned and is clean, or
/// holds only what a person was shown and let through.
pub fn guard_tag_message(
    tag_name: &str,
    message: &str,
    policy: Policy,
) -> Result<(), CommandError> {
    let mut tally = Tally::default();
    scan_message(&format!("tag:{tag_name}"), message.as_bytes(), &mut tally);
    note_scan_completed();
    if tally.is_clean() {
        Ok(())
    } else {
        refuse_unless_shown(Gate::Tag, &policy, Some(&tally), None)
    }
}

/// A path as it may appear in a refusal: file names are text an agent wrote,
/// so they pass the same redaction as everything else that is displayed.
fn shown(path: &str) -> String {
    crate::ledger::redact::full_text(path)
}

/// Which git write a refusal stops. The scan and its report are the same for
/// all; what was stopped, and what fixing it takes, are not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// A commit of the staged changes ([`guard_commit_with_message`]).
    Commit,
    /// A push of the commits the remote does not have
    /// ([`super::range::guard_push`]).
    Push,
    /// The creation of an annotated tag ([`guard_tag_message`]).
    Tag,
    /// Landing a branch on a target in the object database
    /// ([`super::range::guard_land`]).
    Land,
}

impl Gate {
    fn wording(self) -> GateWording {
        match self {
            Self::Commit => GateWording {
                name: "commit",
                stopped: "Commit blocked by the secret scan. Nothing was committed.",
                unread: "The staged changes could not be scanned",
                remedy: "A credential committed to history stays there after the file is fixed: remove it from the staged changes or the commit message.",
                inputs: "staged file",
            },
            Self::Push => GateWording {
                name: "push",
                stopped: "Push blocked by the secret scan. Nothing was pushed.",
                unread: "The commits this push would send could not be scanned",
                remedy: "Each of these is in a commit the push would send, and a later commit that deletes it does not take it out of history: rewrite the commits that added it (an interactive rebase, for example) before pushing. A tag message is replaced by deleting the tag and creating it again.",
                inputs: "input the push would send",
            },
            Self::Tag => GateWording {
                name: "tag",
                stopped: "Tag blocked by the secret scan. Nothing was tagged.",
                unread: "The tag message could not be scanned",
                remedy: "An annotated tag's message is pushed with the tag: remove the credential from the message.",
                inputs: "tag message",
            },
            Self::Land => GateWording {
                name: "land",
                stopped: "Landing blocked by the secret scan. Nothing was merged.",
                unread: "What this branch would land could not be scanned",
                remedy: "Landing would put each of these in the target's history. Rewrite the commits that added it, or delete it on the branch and land a squash. If none of them is a real credential, a person can merge the branch in a checkout.",
                inputs: "input the branch would land",
            },
        }
    }
}

struct GateWording {
    name: &'static str,
    stopped: &'static str,
    unread: &'static str,
    remedy: &'static str,
    inputs: &'static str,
}

/// The typed refusal. Names shapes, paths and line numbers — never a value
/// or the line it sits on.
pub fn refusal(gate: Gate, tally: Option<&Tally>, failure: Option<&ScanFailure>) -> CommandError {
    let words = gate.wording();
    let mut message = String::from(words.stopped);
    if let Some(failure) = failure {
        message.push_str(&format!("\n{}: {}.", words.unread, failure.0));
    }
    let empty = Tally::default();
    let tally = tally.unwrap_or(&empty);
    if tally.hits_total > 0 {
        message.push_str(&format!(
            "\n{} added line{} look{} like a credential:",
            tally.hits_total,
            if tally.hits_total == 1 { "" } else { "s" },
            if tally.hits_total == 1 { "s" } else { "" },
        ));
        for hit in tally.hits.iter().take(NAMED_IN_MESSAGE) {
            message.push_str(&format!(
                "\n  {} at {}:{}",
                hit.rule,
                shown(&hit.path),
                hit.line
            ));
        }
        let unnamed = tally.hits_total.saturating_sub(NAMED_IN_MESSAGE as u64);
        if unnamed > 0 {
            message.push_str(&format!("\n  and {unnamed} more"));
        }
        message.push('\n');
        message.push_str(words.remedy);
    }
    if tally.skipped_total > 0 {
        message.push_str(&format!(
            "\n{} {}{} could not be scanned:",
            tally.skipped_total,
            words.inputs,
            if tally.skipped_total == 1 { "" } else { "s" },
        ));
        for skip in tally.skipped.iter().take(NAMED_IN_MESSAGE) {
            message.push_str(&format!(
                "\n  {} ({})",
                shown(&skip.path),
                skip.reason.describe()
            ));
        }
        let unnamed = tally.skipped_total.saturating_sub(NAMED_IN_MESSAGE as u64);
        if unnamed > 0 {
            message.push_str(&format!("\n  and {unnamed} more"));
        }
    }
    let found = ShownFindings::of(tally, failure);
    let detail = serde_json::json!({
        "gate": words.name,
        "engine": ENGINE,
        "hits": found.hits,
        "hits_total": found.hits_total,
        "skipped": found.skipped,
        "skipped_total": found.skipped_total,
        "failure": found.failure,
    });
    CommandError::typed_with_detail(IpcErrorKind::SecretScanBlocked, message, detail)
}
