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
//! the commit view, can let a refused commit through ([`Policy::HumanOverride`]).

use super::allowlist::{Allowlist, CalendarDate, OverridePolicy, ALLOWLIST_FILE};
use super::override_audit::{
    collect_fingerprints, record_override_event, verify_override_approval, OverrideApproval,
    OverrideGate,
};
use super::{
    note_scan_completed, pair_sections, parse_patch, parse_raw, BlobLines, Paired, RawEntry,
    SkipReason, Tally, ENGINE,
};
use crate::engine::git_cli::{git, git_captured, git_observed, git_with_stdin};
use crate::engine::process::{
    OutputStream, ProcessObserver, DEFAULT_TIMEOUT, MAX_DRAINED_OUTPUT_BYTES,
};
use crate::ipc_error::{CommandError, IpcErrorKind};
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
const DIFF_OPTIONS: [&str; 6] = [
    "--cached",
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
    /// The staged tree object id (`git write-tree`) that this scan read.
    pub tree_oid: String,
    /// Repository override policy read from the staged `.waylode-secrets-ignore`.
    pub policy: OverridePolicy,
    pub duration_ms: u64,
}

/// Read `.waylode-secrets-ignore` from the staged index (never the working
/// tree). Fails closed on git error or malformed syntax.
fn load_staged_allowlist(repo: &Path) -> Result<Option<Allowlist>, ScanFailure> {
    let spec = format!(":{ALLOWLIST_FILE}");
    let run = git_captured(repo, &["rev-parse", "--verify", "--quiet", &spec]).map_err(|_| {
        ScanFailure(format!(
            "git could not check {ALLOWLIST_FILE} in the staged index"
        ))
    })?;
    if run.incomplete.is_some() {
        return Err(ScanFailure(format!(
            "git's answer for staged {ALLOWLIST_FILE} was cut short"
        )));
    }
    let oid = match run.status_code {
        0 => String::from_utf8_lossy(&run.stdout).trim().to_string(),
        1 => return Ok(None),
        _ => {
            return Err(ScanFailure(format!(
                "git could not check {ALLOWLIST_FILE} in the staged index"
            )))
        }
    };
    if oid.is_empty() {
        return Ok(None);
    }
    let bytes = git(repo, &["cat-file", "blob", &oid]).map_err(|_| {
        ScanFailure(format!(
            "git could not read {ALLOWLIST_FILE} from the staged index"
        ))
    })?;
    Allowlist::parse(&bytes).map(Some).map_err(ScanFailure)
}

/// Compute the staged tree OID (`git write-tree`) for the current index.
pub fn staged_tree_oid(repo: &Path) -> Result<String, ScanFailure> {
    let out = git(repo, &["write-tree"])
        .map_err(|_| ScanFailure("git could not hash the staged tree".into()))?;
    let oid = String::from_utf8_lossy(&out).trim().to_string();
    if oid.is_empty() {
        return Err(ScanFailure("git returned an empty staged tree id".into()));
    }
    Ok(oid)
}

fn diff_args<'a>(extra: &[&'a str], pathspec: &'a [String]) -> Vec<&'a str> {
    let mut args = vec!["diff"];
    args.extend_from_slice(&DIFF_OPTIONS);
    args.extend_from_slice(extra);
    if !pathspec.is_empty() {
        args.push("--");
        args.extend(pathspec.iter().map(String::as_str));
    }
    args
}

/// Scan what the next commit would add, limited to `pathspec` when it is not
/// empty. Pass the exact pathspec strings the commit itself is given, so the
/// scan and the commit cannot select different files.
pub fn scan_staged(repo: &Path, pathspec: &[String]) -> Result<StagedScan, ScanFailure> {
    let started = Instant::now();
    let today = CalendarDate::today_utc();
    let allowlist = load_staged_allowlist(repo)?;
    let policy = allowlist.as_ref().map(|a| a.policy).unwrap_or_default();
    let tree_oid = staged_tree_oid(repo)?;
    let raw = git(repo, &diff_args(&["--raw", "-z", "--no-abbrev"], pathspec))
        .map_err(|_| ScanFailure("git could not list the staged changes".into()))?;
    let entries = parse_raw(&raw).ok_or_else(|| {
        ScanFailure("the staged-change listing was not in the expected form".into())
    })?;
    let patch = git(repo, &diff_args(&["-p", "-U0"], pathspec))
        .map_err(|_| ScanFailure("git could not produce the staged diff".into()))?;
    let sections = parse_patch(&patch).map_err(|e| ScanFailure(e.describe().into()))?;
    // Both listings come from one diff queue; `pair_sections` is the one place
    // they are matched, and refuses what it cannot explain.
    let pairs = pair_sections(&sections, &entries).map_err(|m| ScanFailure(m.describe()))?;

    let mut tally = Tally::default();
    let mut blobs: Vec<BlobScanItem<'_>> = Vec::new();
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
                blobs.push(BlobScanItem {
                    entry,
                    repo_path: &entry.path,
                    allowlist: allowlist.as_ref(),
                });
            }
            continue;
        }
        if section.added.is_empty() {
            continue;
        }
        tally.inputs_scanned += 1;
        for (line_no, range) in &section.added {
            tally.scan_line_with_allowlist(
                &entry.path,
                &entry.path,
                *line_no,
                &patch[range.clone()],
                allowlist.as_ref(),
                Some(today),
            );
        }
    }
    if !blobs.is_empty() {
        scan_blobs(repo, &blobs, today, &mut tally)?;
    }
    note_scan_completed();
    Ok(StagedScan {
        tally,
        tree_oid,
        policy,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
}

/// One binary blob queued for [`scan_blobs`].
pub(super) struct BlobScanItem<'a> {
    pub entry: &'a RawEntry,
    pub repo_path: &'a str,
    pub allowlist: Option<&'a Allowlist>,
}

/// Read and scan staged binary blobs by object id, within the per-blob cap
/// and the scan's budget. Every blob left unread is a typed skip.
pub(super) fn scan_blobs(
    repo: &Path,
    blobs: &[BlobScanItem<'_>],
    today: CalendarDate,
    tally: &mut Tally,
) -> Result<(), ScanFailure> {
    let mut request = Vec::new();
    for item in blobs {
        request.extend_from_slice(item.entry.dst_oid.as_bytes());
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
    let mut wanted: Vec<&BlobScanItem<'_>> = Vec::new();
    let mut streamed: Vec<(&BlobScanItem<'_>, u64)> = Vec::new();
    let mut batch_left = BATCH_BUDGET_BYTES;
    let mut stream_left = STREAM_BUDGET_BYTES;
    for (item, line) in blobs.iter().zip(lines) {
        let entry = item.entry;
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
                wanted.push(item);
            }
            (true, "blob", Some(size)) if size <= stream_left => {
                stream_left -= size;
                streamed.push((item, size));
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
    for (item, size) in streamed {
        stream_blob(repo, item, size, today, tally);
    }
    if wanted.is_empty() {
        return Ok(());
    }
    let mut request = Vec::new();
    for item in &wanted {
        request.extend_from_slice(item.entry.dst_oid.as_bytes());
        request.push(b'\n');
    }
    let out = git_with_stdin(repo, &["cat-file", "--batch"], &request)
        .map_err(|_| ScanFailure("git could not read the staged binary files".into()))?;
    let mut at = 0usize;
    for item in wanted {
        let entry = item.entry;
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
                tally.scan_blob_with_allowlist(
                    &entry.path,
                    item.repo_path,
                    &out[body_start..body_start + size],
                    item.allowlist,
                    Some(today),
                );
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
fn stream_blob(
    repo: &Path,
    item: &BlobScanItem<'_>,
    size: u64,
    today: CalendarDate,
    tally: &mut Tally,
) {
    let entry = item.entry;
    // One byte over the declared size, so a stream longer than git said is
    // seen as such rather than cut to fit.
    let cap = usize::try_from(size)
        .unwrap_or(usize::MAX)
        .saturating_add(1);
    let mut blob = StreamedBlob {
        lines: BlobLines::with_allowlist(
            tally,
            &entry.path,
            item.repo_path,
            item.allowlist,
            Some(today),
        ),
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

/// Who may let a refused commit or push through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Policy {
    /// Scan, and refuse on any finding, skip or failed scan.
    Enforce,
    /// A person reviewed a specific refusal and approved overriding only those
    /// exact findings/skips on that exact git object digest. Reachable only
    /// from the UI retry actions: no MCP tool or agent path constructs it.
    HumanOverride(OverrideApproval),
}

/// Rows named in the refusal's text; the detail carries the full lists.
const NAMED_IN_MESSAGE: usize = 5;

/// Context attached to a [`refusal`] so the frontend can display override
/// eligibility and send back the exact finding-bound approval digest.
#[derive(Debug, Clone, Copy)]
pub struct RefusalContext<'a> {
    pub object_digest: Option<&'a str>,
    pub policy: OverridePolicy,
    pub extra_message: Option<&'a str>,
}

impl<'a> RefusalContext<'a> {
    pub fn non_overridable() -> Self {
        Self {
            object_digest: None,
            policy: OverridePolicy {
                allow_override: false,
                require_reason: false,
            },
            extra_message: None,
        }
    }
}

pub(crate) fn rejection_explanation(code: &str) -> &'static str {
    match code {
        "stale_object_digest" => {
            "The previous override is stale because the staged files or target commits changed after the refusal."
        }
        "uncovered_findings" => {
            "The previous override does not cover all findings in the live scan."
        }
        "uncovered_skips" => {
            "The previous override does not cover all skipped inputs in the live scan."
        }
        "gate_mismatch" => "The override approval was issued for a different gate.",
        "truncated_findings_not_overridable" => {
            "Too many findings were reported to review individually; narrow the diff or add an allowlist rule."
        }
        _ => "The previous override approval could not be verified against the live scan.",
    }
}

/// Reject an overridden quick commit when unstaged or untracked working-tree
/// changes appeared after the refusal, without blindly staging them.
pub(crate) fn reject_quick_commit_dirty_worktree(
    repo: &Path,
    approval: &OverrideApproval,
) -> CommandError {
    let live_digest = staged_tree_oid(repo).ok();
    record_override_event(
        repo,
        OverrideGate::Commit,
        false,
        Some("working_tree_changed_since_refusal"),
        live_digest.as_deref(),
        approval,
        None,
    );
    let failure = ScanFailure(
        "working-tree changes appeared after the secret-scan refusal; re-run quick commit to scan them"
            .into(),
    );
    refusal(
        Gate::Commit,
        None,
        Some(&failure),
        RefusalContext::non_overridable(),
    )
}

/// The commit gate. `Ok` means the staged changes were scanned and are clean,
/// or a person supplied a verified, finding-bound override for the exact live
/// staged tree and findings.
pub fn guard_commit(repo: &Path, pathspec: &[String], policy: Policy) -> Result<(), CommandError> {
    match (policy, scan_staged(repo, pathspec)) {
        (Policy::Enforce, Ok(scan)) if scan.tally.is_clean() => {
            log::info!(
                target: "leak_scan",
                "staged changes scanned clean by {ENGINE}: {} inputs, {} lines, {} bytes, {} suppressed in {} ms",
                scan.tally.inputs_scanned,
                scan.tally.lines_scanned,
                scan.tally.bytes_scanned,
                scan.tally.suppressed_total,
                scan.duration_ms
            );
            Ok(())
        }
        (Policy::Enforce, Ok(scan)) => Err(refusal(
            Gate::Commit,
            Some(&scan.tally),
            None,
            RefusalContext {
                object_digest: Some(&scan.tree_oid),
                policy: scan.policy,
                extra_message: None,
            },
        )),
        (Policy::Enforce, Err(failure)) => Err(refusal(
            Gate::Commit,
            None,
            Some(&failure),
            RefusalContext::non_overridable(),
        )),
        (Policy::HumanOverride(approval), Err(failure)) => {
            record_override_event(
                repo,
                OverrideGate::Commit,
                false,
                Some("scan_failed"),
                None,
                &approval,
                None,
            );
            Err(refusal(
                Gate::Commit,
                None,
                Some(&failure),
                RefusalContext::non_overridable(),
            ))
        }
        (Policy::HumanOverride(approval), Ok(scan)) => {
            if scan.tally.is_clean() {
                log::info!(
                    target: "leak_scan",
                    "staged changes scanned clean on retry by {ENGINE}: {} inputs, {} lines, {} bytes, {} suppressed in {} ms",
                    scan.tally.inputs_scanned,
                    scan.tally.lines_scanned,
                    scan.tally.bytes_scanned,
                    scan.tally.suppressed_total,
                    scan.duration_ms
                );
                return Ok(());
            }
            if !scan.policy.allow_override {
                record_override_event(
                    repo,
                    OverrideGate::Commit,
                    false,
                    Some("override_disallowed_by_policy"),
                    Some(&scan.tree_oid),
                    &approval,
                    Some(&scan.tally),
                );
                return Err(refusal(
                    Gate::Commit,
                    Some(&scan.tally),
                    None,
                    RefusalContext {
                        object_digest: Some(&scan.tree_oid),
                        policy: scan.policy,
                        extra_message: Some(
                            "Interactive secret-scan overrides are disabled by repository policy.",
                        ),
                    },
                ));
            }
            if scan.policy.require_reason
                && approval
                    .reason
                    .as_deref()
                    .map(str::trim)
                    .unwrap_or("")
                    .is_empty()
            {
                record_override_event(
                    repo,
                    OverrideGate::Commit,
                    false,
                    Some("override_reason_required"),
                    Some(&scan.tree_oid),
                    &approval,
                    Some(&scan.tally),
                );
                return Err(refusal(
                    Gate::Commit,
                    Some(&scan.tally),
                    None,
                    RefusalContext {
                        object_digest: Some(&scan.tree_oid),
                        policy: scan.policy,
                        extra_message: Some(
                            "Repository policy requires a non-empty reason to override a secret-scan refusal.",
                        ),
                    },
                ));
            }
            match verify_override_approval(
                OverrideGate::Commit,
                &scan.tree_oid,
                &scan.tally,
                &approval,
            ) {
                Ok(()) => {
                    record_override_event(
                        repo,
                        OverrideGate::Commit,
                        true,
                        None,
                        Some(&scan.tree_oid),
                        &approval,
                        Some(&scan.tally),
                    );
                    log::warn!(
                        target: "leak_scan",
                        "commit proceeds past the secret scan on a verified human override for tree {}",
                        scan.tree_oid
                    );
                    Ok(())
                }
                Err(reason) => {
                    record_override_event(
                        repo,
                        OverrideGate::Commit,
                        false,
                        Some(reason),
                        Some(&scan.tree_oid),
                        &approval,
                        Some(&scan.tally),
                    );
                    Err(refusal(
                        Gate::Commit,
                        Some(&scan.tally),
                        None,
                        RefusalContext {
                            object_digest: Some(&scan.tree_oid),
                            policy: scan.policy,
                            extra_message: Some(rejection_explanation(reason)),
                        },
                    ))
                }
            }
        }
    }
}

/// A path as it may appear in a refusal: file names are text an agent wrote,
/// so they pass the same redaction as everything else that is displayed.
fn shown(path: &str) -> String {
    dc_redact::redact_secrets(path)
}

/// Which git write a refusal stops. The scan and its report are the same for
/// both; what was stopped, and what fixing it takes, are not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gate {
    /// A commit of the staged changes ([`guard_commit`]).
    Commit,
    /// A push of the commits the remote does not have
    /// ([`super::range::guard_push`]).
    Push,
    /// A release tag push ([`super::range::guard_push`] with `PushRefs::Tag`).
    Release,
}

impl Gate {
    pub fn override_gate(self) -> OverrideGate {
        match self {
            Self::Commit => OverrideGate::Commit,
            Self::Push => OverrideGate::Push,
            Self::Release => OverrideGate::Release,
        }
    }

    fn wording(self) -> GateWording {
        match self {
            Self::Commit => GateWording {
                name: "commit",
                stopped: "Commit blocked by the secret scan. Nothing was committed.",
                unread: "The staged changes could not be scanned",
                remedy: "A credential committed to history stays there after the file is fixed: remove it from the staged changes.",
                inputs: "staged file",
            },
            Self::Push => GateWording {
                name: "push",
                stopped: "Push blocked by the secret scan. Nothing was pushed.",
                unread: "The commits this push would send could not be scanned",
                remedy: "Each of these is in a commit the push would send, and a later commit that deletes it does not take it out of history: rewrite the commits that added it (an interactive rebase, for example) before pushing.",
                inputs: "input the push would send",
            },
            Self::Release => GateWording {
                name: "release",
                stopped: "Push blocked by the secret scan. Nothing was pushed.",
                unread: "The commits this push would send could not be scanned",
                remedy: "Each of these is in a commit the push would send, and a later commit that deletes it does not take it out of history: rewrite the commits that added it (an interactive rebase, for example) before pushing.",
                inputs: "input the push would send",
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
pub fn refusal(
    gate: Gate,
    tally: Option<&Tally>,
    failure: Option<&ScanFailure>,
    ctx: RefusalContext<'_>,
) -> CommandError {
    let words = gate.wording();
    let mut message = String::from(words.stopped);
    if let Some(extra) = ctx.extra_message {
        message.push('\n');
        message.push_str(extra);
    }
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
    let hits: Vec<serde_json::Value> = tally
        .hits
        .iter()
        .map(|h| serde_json::json!({ "rule": h.rule, "path": shown(&h.path), "line": h.line }))
        .collect();
    let skipped: Vec<serde_json::Value> = tally
        .skipped
        .iter()
        .map(
            |s| serde_json::json!({ "path": shown(&s.path), "reason": s.reason, "bytes": s.bytes }),
        )
        .collect();
    let override_approval = if ctx.policy.allow_override && failure.is_none() {
        ctx.object_digest.and_then(|digest| {
            collect_fingerprints(tally).map(|(finding_fingerprints, skip_fingerprints)| {
                OverrideApproval {
                    gate: gate.override_gate(),
                    object_digest: digest.to_string(),
                    finding_fingerprints,
                    skip_fingerprints,
                    reason: None,
                }
            })
        })
    } else {
        None
    };
    let override_allowed = override_approval.is_some();
    let detail = serde_json::json!({
        "gate": words.name,
        "engine": ENGINE,
        "hits": hits,
        "hits_total": tally.hits_total,
        "suppressed_total": tally.suppressed_total,
        "skipped": skipped,
        "skipped_total": tally.skipped_total,
        "failure": failure.map(|f| f.0.clone()),
        "override_allowed": override_allowed,
        "override_requires_reason": ctx.policy.require_reason,
        "override_approval": override_approval,
    });
    CommandError::typed_with_detail(IpcErrorKind::SecretScanBlocked, message, detail)
}
