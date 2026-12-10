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

use super::{
    note_scan_completed, pair_sections, parse_patch, parse_raw, BlobLines, Hit, Paired, RawEntry,
    Skip, SkipReason, Tally, ENGINE,
};
use crate::engine::git_cli::{git, git_observed, git_with_stdin};
use crate::engine::process::{
    OutputStream, ProcessObserver, DEFAULT_TIMEOUT, MAX_DRAINED_OUTPUT_BYTES,
};
use crate::ipc_error::{CommandError, IpcErrorKind};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::HashSet;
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
    pub duration_ms: u64,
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
        scan_blobs(repo, &blobs, &mut tally)?;
    }
    note_scan_completed();
    Ok(StagedScan {
        tally,
        duration_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    })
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

/// Proof that a person reviewed a specific refusal for a specific git object
/// (the staged tree OID for commits, or the target ref and resolved commit
/// OIDs for pushes and releases) and chose to proceed past those exact
/// findings and skips.
///
/// Carries only git object digests and deterministic SHA-256 fingerprints of
/// redacted finding/skip metadata — never raw secret values or matched lines.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverrideApproval {
    /// Which gate produced this approval (`"commit"` or `"push"`).
    pub gate: String,
    /// Staged tree OID (`git write-tree`) for commit gates, or a SHA-256
    /// digest of the target ref and resolved commit OIDs for push gates.
    pub object_digest: String,
    /// Target ref label for push and release gates (omitted for commit gates).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_ref: Option<String>,
    /// Sorted, deduplicated commit OIDs for push and release gates.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub commit_oids: Vec<String>,
    /// Sorted, deduplicated SHA-256 fingerprints of every reviewed hit.
    #[serde(default)]
    pub hit_fingerprints: Vec<String>,
    /// Sorted, deduplicated SHA-256 fingerprints of every reviewed skip.
    #[serde(default)]
    pub skip_fingerprints: Vec<String>,
    /// Total hit count from the reviewed scan (guards against truncation past
    /// [`super::MAX_REPORTED_HITS`]).
    #[serde(default)]
    pub hits_total: u64,
    /// Total skip count from the reviewed scan (guards against truncation past
    /// [`super::MAX_REPORTED_SKIPS`]).
    #[serde(default)]
    pub skipped_total: u64,
}

fn sha256_hex(parts: &[&[u8]]) -> String {
    let mut hasher = Sha256::new();
    for (idx, part) in parts.iter().enumerate() {
        if idx > 0 {
            hasher.update([0u8]);
        }
        hasher.update(part);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        use std::fmt::Write;
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

fn skip_reason_label(reason: SkipReason) -> &'static str {
    match reason {
        SkipReason::Oversized => "oversized",
        SkipReason::BudgetExhausted => "budget_exhausted",
        SkipReason::Unreadable => "unreadable",
        SkipReason::CommitLimit => "commit_limit",
        SkipReason::TimeLimit => "time_limit",
        SkipReason::Unsupported => "unsupported",
    }
}

/// Deterministic fingerprint of a finding's redacted identity (`rule`, redacted
/// `path`, `line`). Never hashes or stores raw secret values.
pub fn hit_fingerprint(hit: &Hit) -> String {
    let redacted_path = shown(&hit.path);
    let line = hit.line.to_string();
    sha256_hex(&[
        b"hit",
        hit.rule.as_bytes(),
        redacted_path.as_bytes(),
        line.as_bytes(),
    ])
}

/// Deterministic fingerprint of a skipped input (`path` redacted, `reason`,
/// optional `bytes`).
pub fn skip_fingerprint(skip: &Skip) -> String {
    let redacted_path = shown(&skip.path);
    let bytes = skip.bytes.map_or_else(String::new, |b| b.to_string());
    sha256_hex(&[
        b"skip",
        redacted_path.as_bytes(),
        skip_reason_label(skip.reason).as_bytes(),
        bytes.as_bytes(),
    ])
}

fn collect_fingerprints(tally: &Tally) -> (Vec<String>, Vec<String>) {
    let mut hit_fps: Vec<String> = tally.hits.iter().map(hit_fingerprint).collect();
    hit_fps.sort();
    hit_fps.dedup();
    let mut skip_fps: Vec<String> = tally.skipped.iter().map(skip_fingerprint).collect();
    skip_fps.sort();
    skip_fps.dedup();
    (hit_fps, skip_fps)
}

impl OverrideApproval {
    /// Build an approval bound to a commit gate's staged tree OID and findings.
    pub fn for_commit(tree_oid: String, tally: &Tally) -> Self {
        let (hit_fingerprints, skip_fingerprints) = collect_fingerprints(tally);
        Self {
            gate: Gate::Commit.wording().name.to_string(),
            object_digest: tree_oid,
            target_ref: None,
            commit_oids: Vec::new(),
            hit_fingerprints,
            skip_fingerprints,
            hits_total: tally.hits_total,
            skipped_total: tally.skipped_total,
        }
    }

    /// Build an approval bound to a push or release gate's target ref,
    /// resolved commit OIDs, and findings.
    pub fn for_push(
        target_ref: String,
        mut commit_oids: Vec<String>,
        non_commits: &[String],
        tally: &Tally,
    ) -> Self {
        let redacted_target = shown(&target_ref);
        commit_oids.sort();
        commit_oids.dedup();
        let mut sorted_non_commits: Vec<String> = non_commits.iter().map(|s| shown(s)).collect();
        sorted_non_commits.sort();
        sorted_non_commits.dedup();

        let mut hasher = Sha256::new();
        hasher.update(b"push\0");
        hasher.update(redacted_target.as_bytes());
        hasher.update(b"\0commits\0");
        for oid in &commit_oids {
            hasher.update(oid.as_bytes());
            hasher.update([0u8]);
        }
        hasher.update(b"non_commits\0");
        for nc in &sorted_non_commits {
            hasher.update(nc.as_bytes());
            hasher.update([0u8]);
        }
        let digest = hasher.finalize();
        let mut object_digest = String::with_capacity(digest.len() * 2);
        for byte in digest {
            use std::fmt::Write;
            let _ = write!(&mut object_digest, "{byte:02x}");
        }

        let (hit_fingerprints, skip_fingerprints) = collect_fingerprints(tally);
        Self {
            gate: Gate::Push.wording().name.to_string(),
            object_digest,
            target_ref: Some(redacted_target),
            commit_oids,
            hit_fingerprints,
            skip_fingerprints,
            hits_total: tally.hits_total,
            skipped_total: tally.skipped_total,
        }
    }

    /// Verify that this reviewed approval still covers `live`.
    ///
    /// Fails closed on any mismatch in gate, object digest, target ref,
    /// resolved commit OIDs, or unreviewed hits/skips.
    pub(crate) fn matches(&self, live: &Self) -> Result<(), &'static str> {
        if self.gate != live.gate {
            return Err("gate_mismatch");
        }
        if self.object_digest.is_empty()
            || self.object_digest != live.object_digest
            || self.target_ref != live.target_ref
            || self.commit_oids != live.commit_oids
        {
            return Err("object_oid_mismatch");
        }
        if live.hits_total > self.hits_total {
            return Err("findings_mismatch");
        }
        let approved_hits: HashSet<&str> =
            self.hit_fingerprints.iter().map(String::as_str).collect();
        if live
            .hit_fingerprints
            .iter()
            .any(|fp| !approved_hits.contains(fp.as_str()))
        {
            return Err("findings_mismatch");
        }
        if live.skipped_total > self.skipped_total {
            return Err("skips_mismatch");
        }
        let approved_skips: HashSet<&str> =
            self.skip_fingerprints.iter().map(String::as_str).collect();
        if live
            .skip_fingerprints
            .iter()
            .any(|fp| !approved_skips.contains(fp.as_str()))
        {
            return Err("skips_mismatch");
        }
        Ok(())
    }
}

/// Compute the staged tree OID (`git write-tree`) for the current index.
pub(crate) fn staged_tree_oid(repo: &Path) -> Result<String, ScanFailure> {
    let out = git(repo, &["write-tree"])
        .map_err(|_| ScanFailure("git could not compute the staged tree id".into()))?;
    let oid = String::from_utf8_lossy(&out).trim().to_string();
    if oid.is_empty() {
        return Err(ScanFailure("git returned an empty staged tree id".into()));
    }
    Ok(oid)
}

/// Record an accepted (`ok`) or rejected (`blocked`) secret-scan override in
/// `crate::ledger`. Never writes raw secret values or matched lines.
pub(crate) fn record_override_event(
    repo: &Path,
    gate: Gate,
    accepted: bool,
    live: Option<&OverrideApproval>,
    approval: &OverrideApproval,
    tally: Option<&Tally>,
    reason: Option<&str>,
) {
    let repo_text = repo.to_string_lossy().into_owned();
    let address = crate::ledger::bindings::repository_address(&repo_text).ok();
    let anchor = address
        .as_ref()
        .map(|address| address.anchor.clone())
        .unwrap_or_else(|| repo_text.clone());
    let worktree = address
        .and_then(|address| (address.worktree != address.anchor).then_some(address.worktree));

    let empty = Tally::default();
    let tally = tally.unwrap_or(&empty);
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

    let live_object_oid = live.map(|l| l.object_digest.as_str());
    let object = live_object_oid
        .filter(|s| !s.is_empty())
        .or_else(|| (!approval.object_digest.is_empty()).then_some(approval.object_digest.as_str()))
        .map(str::to_string);

    let detail = serde_json::json!({
        "gate": gate.wording().name,
        "engine": ENGINE,
        "object_oid": live_object_oid,
        "approved_object_oid": approval.object_digest,
        "target_ref": live
            .and_then(|l| l.target_ref.as_deref())
            .or(approval.target_ref.as_deref())
            .map(shown),
        "commit_oids": live
            .map(|l| &l.commit_oids)
            .filter(|oids| !oids.is_empty())
            .unwrap_or(&approval.commit_oids),
        "reason": reason,
        "hits": hits,
        "hits_total": tally.hits_total,
        "skipped": skipped,
        "skipped_total": tally.skipped_total,
    });

    let _ = crate::ledger::record(crate::ledger::Draft {
        repo_path: anchor,
        worktree_path: worktree,
        actor_kind: Some(crate::ledger::ActorKind::Human),
        action: "secret_scan.override".to_string(),
        object,
        outcome: Some(if accepted {
            crate::ledger::Outcome::Ok
        } else {
            crate::ledger::Outcome::Blocked
        }),
        detail_json: serde_json::to_string(&detail).ok(),
        ..Default::default()
    });
}

/// Who may let a refused commit or push through.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Policy {
    /// Scan, and refuse on any finding, skip or failed scan.
    Enforce,
    /// A person saw the refusal in the UI and chose to proceed past the exact
    /// reviewed object and finding set. Reachable only from the desktop UI's
    /// override action: no MCP tool or agent path constructs it.
    HumanOverride(OverrideApproval),
}

/// Rows named in the refusal's text; the detail carries the full lists.
const NAMED_IN_MESSAGE: usize = 5;

/// The commit gate. `Ok` means the staged changes were scanned and are clean,
/// or a person overrode the gate with a matching [`OverrideApproval`].
pub fn guard_commit(repo: &Path, pathspec: &[String], policy: Policy) -> Result<(), CommandError> {
    match policy {
        Policy::Enforce => match scan_staged(repo, pathspec) {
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
            Ok(scan) => {
                let approval = staged_tree_oid(repo)
                    .ok()
                    .map(|oid| OverrideApproval::for_commit(oid, &scan.tally));
                Err(refusal_with_approval(
                    Gate::Commit,
                    Some(&scan.tally),
                    None,
                    approval.as_ref(),
                    None,
                ))
            }
            Err(failure) => Err(refusal_with_approval(
                Gate::Commit,
                None,
                Some(&failure),
                None,
                None,
            )),
        },
        Policy::HumanOverride(approval) => {
            let tree_oid = match staged_tree_oid(repo) {
                Ok(oid) => oid,
                Err(failure) => {
                    record_override_event(
                        repo,
                        Gate::Commit,
                        false,
                        None,
                        &approval,
                        None,
                        Some("scan_failed"),
                    );
                    return Err(refusal_with_approval(
                        Gate::Commit,
                        None,
                        Some(&failure),
                        None,
                        Some("scan_failed"),
                    ));
                }
            };
            let scan = match scan_staged(repo, pathspec) {
                Ok(scan) => scan,
                Err(failure) => {
                    record_override_event(
                        repo,
                        Gate::Commit,
                        false,
                        None,
                        &approval,
                        None,
                        Some("scan_failed"),
                    );
                    return Err(refusal_with_approval(
                        Gate::Commit,
                        None,
                        Some(&failure),
                        None,
                        Some("scan_failed"),
                    ));
                }
            };
            let live = OverrideApproval::for_commit(tree_oid, &scan.tally);
            match approval.matches(&live) {
                Ok(()) => {
                    record_override_event(
                        repo,
                        Gate::Commit,
                        true,
                        Some(&live),
                        &approval,
                        Some(&scan.tally),
                        None,
                    );
                    log::warn!(
                        target: "leak_scan",
                        "commit proceeds past the secret scan on a person's verified override for tree {}",
                        live.object_digest
                    );
                    Ok(())
                }
                Err(reason) => {
                    record_override_event(
                        repo,
                        Gate::Commit,
                        false,
                        Some(&live),
                        &approval,
                        Some(&scan.tally),
                        Some(reason),
                    );
                    let fresh_approval = (!scan.tally.is_clean()).then_some(&live);
                    Err(refusal_with_approval(
                        Gate::Commit,
                        Some(&scan.tally),
                        None,
                        fresh_approval,
                        Some(reason),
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
    /// Landing commits from a branch onto a target branch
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
            Self::Land => GateWording {
                name: "land",
                stopped: "Landing blocked by the secret scan. Nothing was merged.",
                unread: "The commits this branch would land could not be scanned",
                remedy: "Each of these is in a commit the branch would land: remove or rewrite the credential on the branch before landing.",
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
pub fn refusal(
    gate: Gate,
    tally: Option<&Tally>,
    failure: Option<&ScanFailure>,
    override_approval: Option<&OverrideApproval>,
) -> CommandError {
    refusal_with_approval(gate, tally, failure, override_approval, None)
}

/// Internal refusal builder that also explains a rejected stale override.
pub(crate) fn refusal_with_approval(
    gate: Gate,
    tally: Option<&Tally>,
    failure: Option<&ScanFailure>,
    override_approval: Option<&OverrideApproval>,
    stale_override_reason: Option<&str>,
) -> CommandError {
    let words = gate.wording();
    let mut message = String::from(words.stopped);
    if stale_override_reason.is_some() {
        message.push_str(
            "\nThe previous secret-scan override no longer matches the current changes; review the current findings before overriding again.",
        );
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
    let mut detail = serde_json::json!({
        "gate": words.name,
        "engine": ENGINE,
        "hits": hits,
        "hits_total": tally.hits_total,
        "skipped": skipped,
        "skipped_total": tally.skipped_total,
        "failure": failure.map(|f| f.0.clone()),
    });
    if let Some(approval) = override_approval {
        detail["override_approval"] = serde_json::json!(approval);
    }
    if let Some(reason) = stale_override_reason {
        detail["override_rejected_reason"] = serde_json::json!(reason);
    }
    CommandError::typed_with_detail(IpcErrorKind::SecretScanBlocked, message, detail)
}
