//! Whether a board task has been verified, read from the evidence Manvi stores.
//!
//! An agent's `gitpulse_complete_task(done)` is a claim, not a result. Manvi's
//! `work.verify.task` gathers its own evidence for a task (the operator's
//! verification command, the rigor gates, DevMap's affected tests and a
//! read-only critic over each acceptance criterion) and persists the verdict
//! as a dc-store evidence row of type `work.verify.task`, keyed by the board
//! item id. This module reads that row and nothing else: GitPulse never
//! re-judges a task, it only declines to take an agent's word where Manvi has
//! not vouched for it.
//!
//! How the record is read. The profile workbench store the sidecar writes is
//! the store GitPulse already opens in-process (`dc_store::Store`), so the
//! newest `work.verify.task` evidence row for the item is read from it
//! directly. No sidecar call is needed to complete a task, so completing one
//! works with the sidecar down.
//!
//! The gate fails closed. Everything short of a settled `passed` record whose
//! head is still the head of the worktree it was taken in, or whose head has
//! landed on the default branch, is a hold, and a check that could not run
//! (unreadable store, unreadable head, unparseable record, unreadable
//! ancestry) is a hold that says so, never a quiet pass.
//!
//! Landed work. A lane's commit M is merged and the lane's worktree moves on
//! or is removed: the worktree no longer answers for M. A settled `passed`
//! record for this task and repository whose head M is an ancestor of (or is)
//! the default branch's tip still counts. The default branch and its tip are
//! read from the card's own repository (the checkout its identity names),
//! never from the record's worktree, which may be gone. If the default branch
//! cannot be resolved, M is unknown to the repository, or git fails, the card
//! is held and the message says which.
//!
//! What a claim verifies. The target of a claim is the `repo_path` the agent
//! passed to `gitpulse_complete_task`: that checkout, at its HEAD when the
//! claim was made. Pass the lane's own worktree, not the repository's main
//! checkout, or the commit judged is the main checkout's tip.

pub(crate) mod memo;
pub(crate) use memo::Memo;

use super::intake::resolve;
use super::WorkbenchError;
use crate::ipc_error::CommandError;
use dc_store::Store;
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::path::Path;

/// The dc-store evidence type Manvi stores a verification record under.
pub(crate) const EVIDENCE_TYPE: &str = "work.verify.task";
/// The state the host's own record carries when verification could not be
/// started or never answered. Manvi never writes it; it is a different thing
/// from a `failed` or `degraded` verdict, which Manvi reached by running.
pub(crate) const STATE_COULD_NOT_RUN: &str = "could_not_run";
/// Bound on the per-criterion text carried into a task's history.
const MAX_SUMMARY_CHARS: usize = 1500;

/// One acceptance criterion's finding, as Manvi recorded it.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, serde::Serialize)]
pub(crate) struct Criterion {
    #[serde(default)]
    pub index: i64,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub findings: Vec<String>,
}

/// The fields of Manvi's `VerifyRecord` the board needs.
#[derive(Debug, Clone, Default, Deserialize, PartialEq, serde::Serialize)]
pub(crate) struct Record {
    #[serde(default)]
    pub request_id: String,
    #[serde(default)]
    pub item_id: String,
    #[serde(default)]
    pub state: String,
    #[serde(default)]
    pub outcome: String,
    #[serde(default)]
    pub worktree: String,
    #[serde(default)]
    pub head: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tree_oid: Option<String>,
    /// Canonical SHA-256 aggregate input digest for this verification record,
    /// when all target inputs were hashed deterministically.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub input_digest: Option<String>,
    /// Per-target canonical SHA-256 input digests (`target_id -> input_digest`)
    /// enabling cross-task verdict reuse for unchanged targets.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub target_digests: BTreeMap<String, String>,
    /// Toolchain fingerprint captured when this verdict was produced.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub toolchain_fingerprint: Option<String>,
    /// Repository identity (`local:<git-dir>`) this verdict belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub repository_identity: Option<String>,
    #[serde(default)]
    pub criteria: Vec<Criterion>,
    #[serde(default)]
    pub degraded: Vec<String>,
    #[serde(default)]
    pub critic_summary: String,
}

impl Record {
    /// Bytes of heap this record holds, for the memo's budget: the text of each
    /// field and of each criterion, finding and degraded line, and their
    /// headers.
    pub(crate) fn heap_bytes(&self) -> usize {
        const STRING: usize = std::mem::size_of::<String>();
        let fields = [
            &self.request_id,
            &self.item_id,
            &self.state,
            &self.outcome,
            &self.worktree,
            &self.head,
            &self.critic_summary,
        ]
        .iter()
        .map(|text| text.len())
        .sum::<usize>()
            + self.tree_oid.as_ref().map_or(0, String::len)
            + self.input_digest.as_ref().map_or(0, String::len)
            + self.toolchain_fingerprint.as_ref().map_or(0, String::len)
            + self.repository_identity.as_ref().map_or(0, String::len)
            + self
                .target_digests
                .iter()
                .map(|(k, v)| STRING * 2 + k.len() + v.len())
                .sum::<usize>();
        let criteria: usize = self
            .criteria
            .iter()
            .map(|criterion| {
                std::mem::size_of::<Criterion>()
                    + criterion.text.len()
                    + criterion.status.len()
                    + criterion
                        .findings
                        .iter()
                        .map(|finding| STRING + finding.len())
                        .sum::<usize>()
            })
            .sum();
        let degraded: usize = self.degraded.iter().map(|line| STRING + line.len()).sum();
        std::mem::size_of::<Self>() + fields + criteria + degraded
    }
}

/// What the gate decided for a claim of `done`.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Gate {
    /// A settled `passed` record for the current head; the summary goes into
    /// the task's history.
    Passed(String),
    /// Not established. The reason says which check failed or could not run.
    Held(String),
}

fn parse_record(data: &str) -> Result<Record, String> {
    serde_json::from_str(data).map_err(|e| {
        format!(
            "the newest verification record could not be parsed, so no verdict is established: {e}"
        )
    })
}

/// The gate for a claim of `done` on `item_id`, a task of the repository whose
/// identity is `repository_identity`, judged on the newest record `memo` holds
/// for it ([`Memo::latest`]: the one reader, a single newest-first walk held
/// while the store has not changed). The caller names the memo: a caller that
/// carries a backend asks the backend's, so a test can give each run its own,
/// and one with none asks [`Memo::shared`].
///
/// `claimant_head` is the commit the caller claims done for: the claim's head
/// for the driver, the checkout's HEAD for a claim made through
/// `complete_task`. `None` is a head that could not be read. It matters only
/// to the landed path: a pass whose worktree no longer answers for it counts
/// only when it is for exactly the claimed commit.
pub(crate) fn check(
    memo: &Memo,
    store: &Store,
    item_id: &str,
    repository_identity: &str,
    claimant_head: Option<&str>,
) -> Gate {
    match memo.latest(store, item_id) {
        Err(reason) => Gate::Held(reason),
        Ok(None) => Gate::Held(
            "no verification record exists for this task: Manvi's work.verify.task has not judged it".into(),
        ),
        Ok(Some(record)) => judge(
            &record,
            item_id,
            repository_identity,
            &current_head,
            &landed_on_default,
            claimant_head,
        ),
    }
}

/// Like [`check`], but when the task has no passing task-local verdict yet and
/// `required_target_digests` is provided, checks whether every required target
/// has an exact settled passing verdict in the shared cross-task memo index for
/// `repository_identity`.
///
/// Fails closed: if `required_target_digests` is `None` or empty, if any
/// digest is not a valid 64-char SHA-256 hex string, or if any single target
/// lacks a matching settled `passed` verdict, returns `Gate::Held`.
pub(crate) fn check_with_target_digests(
    memo: &Memo,
    store: &Store,
    item_id: &str,
    repository_identity: &str,
    claimant_head: Option<&str>,
    required_target_digests: Option<&BTreeMap<String, String>>,
) -> Gate {
    let direct = check(memo, store, item_id, repository_identity, claimant_head);
    if matches!(direct, Gate::Passed(_)) {
        return direct;
    }
    let Some(required) = required_target_digests else {
        return direct;
    };
    if required.is_empty() || repository_identity.trim().is_empty() {
        return direct;
    }
    if !required
        .iter()
        .all(|(t, d)| !t.trim().is_empty() && is_sha256_digest(d))
    {
        return Gate::Held(
            "target input digests could not be hashed deterministically; running fresh verification"
                .into(),
        );
    }
    match memo.lookup_target_verdicts(store, repository_identity, required) {
        Ok(matched) => judge_target_verdicts(required, &matched, direct),
        Err(reason) => Gate::Held(reason),
    }
}

/// Pure cross-task target verdict judge: accepts only when every required
/// `(target_id, input_digest)` has a settled `passed` verdict with an exact
/// digest match.
pub(crate) fn judge_target_verdicts(
    required: &BTreeMap<String, String>,
    matched: &BTreeMap<String, Record>,
    fallback_hold: Gate,
) -> Gate {
    if required.is_empty() {
        return fallback_hold;
    }
    let mut sources = Vec::with_capacity(required.len());
    for (target_id, digest) in required {
        if !is_sha256_digest(digest) {
            return Gate::Held(format!(
                "target {target_id:?} has an invalid input digest; running fresh verification"
            ));
        }
        let Some(rec) = matched.get(target_id) else {
            return fallback_hold;
        };
        if rec.state != "settled" || rec.outcome != "passed" {
            return fallback_hold;
        }
        let exact_match = rec.target_digests.get(target_id) == Some(digest)
            || rec.input_digest.as_deref() == Some(digest.as_str());
        if !exact_match {
            return fallback_hold;
        }
        sources.push(format!(
            "{target_id} (cached from {} / {})",
            rec.item_id,
            short(digest)
        ));
    }
    Gate::Passed(format!(
        "Verification passed via shared input-digest cache for {} target(s): {}.",
        sources.len(),
        sources.join(", ")
    ))
}

fn is_sha256_digest(text: &str) -> bool {
    text.len() == 64
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// What the spawn-gate report calls the launches [`current_head`] makes.
pub(crate) const CURRENT_HEAD_SOURCE: &str = "verification_gate.current_head";

/// HEAD of the worktree a verification was taken in, as it is now.
pub(crate) fn current_head(worktree: &str) -> Result<String, CommandError> {
    // The driver asks this of every held card every sweep, and the board asks
    // it per card on every refresh. HEAD is a function of HEAD and the one ref
    // it names (plus packed-refs), so only those files are stamped: stamping the
    // whole ref store made every ref move anywhere in the repository, by any
    // of the agents sharing it, a miss and a process. Anything the narrow stamp
    // cannot name exactly (a symref to a symref, reftable) falls back to the
    // whole-store stamp inside `git_text_head`. An unchanged worktree is
    // answered from the ref cache by file stats, with no process.
    crate::engine::process::with_spawn_source(CURRENT_HEAD_SOURCE, || {
        crate::engine::ref_cache::git_text_head(
            Path::new(worktree),
            &["rev-parse", "--verify", "HEAD^{commit}"],
        )
    })
    .map(|head| head.trim().to_owned())
}

/// What the spawn-gate report calls the launches [`landed_on_default`] makes.
pub(crate) const LANDED_SOURCE: &str = "verification_gate.landed_on_default";
/// What the spawn-gate report calls the launches [`resolve_tree_oid`] makes.
pub(crate) const TREE_OID_SOURCE: &str = "verification_gate.tree_oid";

/// A full, lowercase commit id: 40 hex digits (SHA-1) or 64 (SHA-256), exactly.
pub(crate) fn is_full_commit_id(text: &str) -> bool {
    matches!(text.len(), 40 | 64)
        && text
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Resolves `<commit>^{tree}` in `checkout`, verifying first that `commit` is
/// a full commit id that resolves to itself (no ref-name spoofing).
fn resolve_tree_oid(checkout: &Path, commit: &str) -> Result<String, String> {
    if !is_full_commit_id(commit) {
        return Err(format!("{commit:?} is not a full commit id"));
    }
    let commit_spec = format!("{commit}^{{commit}}");
    let resolved_commit = crate::engine::process::with_spawn_source(TREE_OID_SOURCE, || {
        crate::engine::git_cli::git_text(
            checkout,
            &["rev-parse", "--verify", "--end-of-options", &commit_spec],
        )
    })
    .map_err(|e| {
        format!(
            "the commit {commit:?} could not be resolved: {}",
            e.message()
        )
    })?;
    if resolved_commit.trim() != commit {
        return Err(format!(
            "the head {commit:?} does not resolve to itself (it resolves to {:?})",
            resolved_commit.trim()
        ));
    }
    let tree_spec = format!("{commit}^{{tree}}");
    let tree = crate::engine::process::with_spawn_source(TREE_OID_SOURCE, || {
        crate::engine::git_cli::git_text(
            checkout,
            &["rev-parse", "--verify", "--end-of-options", &tree_spec],
        )
    })
    .map_err(|e| {
        format!(
            "the tree of {commit:?} could not be resolved: {}",
            e.message()
        )
    })?;
    let tree = tree.trim().to_owned();
    if !is_full_commit_id(&tree) {
        return Err(format!("the resolved tree {tree:?} is not a valid OID"));
    }
    Ok(tree)
}

/// Tree OID for `record`: uses `record.tree_oid` if present (validated as a
/// full OID), otherwise resolves `<record.head>^{tree}` from `checkout`.
fn record_tree_oid(checkout: &Path, record: &Record) -> Result<String, String> {
    if let Some(tree) = record.tree_oid.as_deref() {
        if !is_full_commit_id(tree) {
            return Err(format!("the recorded tree_oid {tree:?} is not a valid OID"));
        }
        return Ok(tree.to_owned());
    }
    resolve_tree_oid(checkout, &record.head)
}

/// Whether `candidate_commit`'s exact tree OID matches `record`'s verified tree.
/// Fails closed (`Ok(false)` or `Err`) if either OID cannot be resolved.
fn trees_match(checkout: &Path, candidate_commit: &str, record: &Record) -> Result<bool, String> {
    let claimant_tree = resolve_tree_oid(checkout, candidate_commit)?;
    let record_tree = record_tree_oid(checkout, record)?;
    Ok(claimant_tree == record_tree)
}

/// The local checkout a repository identity (`local:<git dir>`) names, when it
/// is a directory on this machine.
pub(crate) fn checkout_of(repository_identity: &str) -> Option<String> {
    let git_dir = Path::new(repository_identity.strip_prefix("local:")?);
    // By path component, not text: the identity spells a Windows checkout
    // `\\?\C:\...\.git`, with a backslash before `.git`.
    let checkout = match git_dir.file_name() {
        Some(name) if name == ".git" => git_dir
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())?,
        _ => git_dir,
    };
    if !checkout.is_dir() {
        return None;
    }
    checkout.to_str().map(str::to_owned)
}

/// Whether `commit` is the tip of, or an ancestor of, the default branch of the
/// repository `repository_identity` names. `Err` says what could not be read:
/// that is not a "no".
pub(crate) fn landed_on_default(repository_identity: &str, commit: &str) -> Result<bool, String> {
    if !is_full_commit_id(commit) {
        return Err(format!("{commit:?} is not a full commit id"));
    }
    let checkout = checkout_of(repository_identity)
        .ok_or_else(|| "the task's repository has no local checkout to read".to_owned())?;
    let checkout = Path::new(&checkout);
    let tip = crate::engine::git_reader::default_base(checkout)
        .checked()
        .map_err(|e| format!("the default branch could not be read: {}", e.message()))?
        .base
        .map(|(_, oid)| oid)
        .ok_or_else(|| "the repository has no default branch".to_owned())?;
    // A name that is shaped like an id (a tag, a branch) resolves to whatever
    // it names; only the id itself, byte for byte, is the verified commit.
    let spec = format!("{commit}^{{commit}}");
    let resolved = crate::engine::process::with_spawn_source(LANDED_SOURCE, || {
        crate::engine::git_cli::git_text(
            checkout,
            &["rev-parse", "--verify", "--end-of-options", &spec],
        )
    })
    .map_err(|e| format!("the verified commit could not be resolved: {}", e.message()))?;
    if resolved.trim() != commit {
        return Err(format!(
            "the verified head {commit:?} does not resolve to itself (it resolves to {:?})",
            resolved.trim()
        ));
    }
    crate::engine::process::with_spawn_source(LANDED_SOURCE, || {
        crate::harness::review::contains(checkout, &tip, commit)
    })
    .map_err(|e| e.message().to_owned())
}

pub(crate) fn judge(
    record: &Record,
    item_id: &str,
    repository_identity: &str,
    head_of: &dyn Fn(&str) -> Result<String, CommandError>,
    landed: &dyn Fn(&str, &str) -> Result<bool, String>,
    claimant_head: Option<&str>,
) -> Gate {
    let verdict = summarize(record);
    if record.item_id != item_id {
        return Gate::Held(format!(
            "the newest verification record is for another task ({:?}), not this one",
            record.item_id
        ));
    }
    if record.state == STATE_COULD_NOT_RUN {
        return Gate::Held(format!(
            "verification could not run, so no verdict exists. {verdict}"
        ));
    }
    if record.state != "settled" {
        return Gate::Held(format!(
            "verification is still {:?}; no verdict yet. {verdict}",
            record.state
        ));
    }
    if record.outcome != "passed" {
        return Gate::Held(format!(
            "verification did not pass (outcome {:?}). {verdict}",
            record.outcome
        ));
    }
    if record.head.trim().is_empty() || record.worktree.trim().is_empty() {
        return Gate::Held(
            "the verification record names no worktree or head, so it cannot be tied to the work"
                .into(),
        );
    }
    // Why the worktree no longer answers for the verified commit. Everything
    // short of "it is still at that head" lands here, and only landed work
    // can still be a pass.
    let moved = match resolve(&record.worktree) {
        Ok(local) if local.identity != repository_identity => {
            return Gate::Held(format!(
                "the verified worktree {:?} belongs to another repository",
                record.worktree
            ))
        }
        Ok(_) => match head_of(&record.worktree) {
            Err(error) => format!(
                "the head of the verified worktree could not be read, so the verdict cannot be tied to the work: {error}", error = error.message()
            ),
            Ok(head) if head != record.head => {
                if trees_match(Path::new(&record.worktree), &head, record) == Ok(true) {
                    return Gate::Passed(verdict);
                }
                format!(
                    "verification passed for {} but the worktree is now at {}; the work changed after it was verified. Verify again",
                    short(&record.head),
                    short(&head)
                )
            }
            Ok(_) => return Gate::Passed(verdict),
        },
        Err(error) => format!(
            "the verified worktree {:?} could not be resolved: {}",
            record.worktree, error.message
        ),
    };
    // Landed work is a pass for the commit it was verified at, or a commit
    // whose exact tree OID equals the verified commit's tree (e.g. rebase or
    // squash with identical tree). Commits with different trees were never judged.
    let landed_commit = match claimant_head {
        None => {
            return Gate::Held(format!(
                "{moved}; the head the claim is for could not be read, so the verified commit {} cannot be tied to it",
                short(&record.head)
            ))
        }
        Some(claimed) if claimed != record.head => {
            let equivalent = checkout_of(repository_identity).is_some_and(|checkout| {
                trees_match(Path::new(&checkout), claimed, record) == Ok(true)
            });
            if !equivalent {
                return Gate::Held(format!(
                    "{moved}; the claim is for {} but the verified commit is {}. Verify again",
                    short(claimed),
                    short(&record.head)
                ));
            }
            claimed
        }
        Some(claimed) => claimed,
    };
    match landed(repository_identity, landed_commit) {
        Ok(true) => Gate::Passed(format!(
            "{verdict}\nThe verified commit {} is on the default branch.",
            short(landed_commit)
        )),
        Ok(false) => Gate::Held(format!(
            "{moved}; the verified commit {} is not on the default branch either",
            short(landed_commit)
        )),
        Err(why) => Gate::Held(format!(
            "{moved}; whether the verified commit {} reached the default branch could not be read: {why}",
            short(landed_commit)
        )),
    }
}

fn short(oid: &str) -> &str {
    oid.get(..12).unwrap_or(oid)
}

/// One bounded paragraph for the task's history: outcome, head, the criteria
/// that were not met and what Manvi could not check.
pub(crate) fn summarize(record: &Record) -> String {
    if record.state == STATE_COULD_NOT_RUN {
        return format!(
            "Verification could not run for {}: {}",
            short(&record.head),
            record.degraded.join("; ")
        );
    }
    let mut text = format!(
        "Verification {} for {} (request {}).",
        if record.outcome.is_empty() {
            "unsettled"
        } else {
            &record.outcome
        },
        short(&record.head),
        record.request_id
    );
    for criterion in &record.criteria {
        text.push_str(&format!(
            "\n- criterion {}: {}",
            criterion.index, criterion.status
        ));
        if criterion.status != "met" {
            text.push_str(&format!(" - {}", criterion.text));
            for finding in &criterion.findings {
                text.push_str(&format!("\n    {finding}"));
            }
        }
    }
    for item in &record.degraded {
        text.push_str(&format!("\n- not checked: {item}"));
    }
    if text.chars().count() > MAX_SUMMARY_CHARS {
        text = text.chars().take(MAX_SUMMARY_CHARS - 1).collect::<String>() + "…";
    }
    text
}

/// A host request to start verifying a task. The request names no command and
/// no criteria: Manvi takes both from the stored item and from the operator's
/// own scope, so the only thing GitPulse supplies is which work to judge.
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct StartInput {
    id: String,
    request_id: String,
    worktree: String,
    base: String,
    /// The commit to judge; the worktree's current head when absent, which is
    /// the head the gate compares a later claim against.
    head: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct GetInput {
    id: String,
    request_id: Option<String>,
}

fn invalid(message: &str) -> WorkbenchError {
    WorkbenchError::new("invalid_input", message)
}

fn object_input<T: for<'de> Deserialize<'de>>(input: &str) -> Result<T, WorkbenchError> {
    if input.len() > 8192 || !input.trim_start().starts_with('{') {
        return Err(invalid(
            "A verification request is a JSON object under 8 KiB.",
        ));
    }
    serde_json::from_str(input).map_err(|e| invalid(&e.to_string()))
}

/// Params for Manvi's `work.verify.task`, validated before any process I/O.
pub(crate) fn start_params(input: &str) -> Result<Value, WorkbenchError> {
    let parsed: StartInput = object_input(input)?;
    if !super::is_record_id(&parsed.id) || !super::is_record_id(&parsed.request_id) {
        return Err(invalid(
            "Verification requires valid task and request identities.",
        ));
    }
    if parsed.base.trim().is_empty() || parsed.worktree.trim().is_empty() {
        return Err(invalid(
            "Verification requires a worktree and a base revision.",
        ));
    }
    let head = match parsed
        .head
        .as_deref()
        .map(str::trim)
        .filter(|h| !h.is_empty())
    {
        Some(head) => head.to_owned(),
        None => current_head(&parsed.worktree).map_err(|e| {
            WorkbenchError::new(
                "repository_unavailable",
                format!(
                    "The worktree's head could not be read: {e}",
                    e = e.message()
                ),
            )
        })?,
    };
    Ok(json!({
        "item_id": parsed.id,
        "request_id": parsed.request_id,
        "worktree": parsed.worktree,
        "base": parsed.base.trim(),
        "head": head,
    }))
}

/// Params for Manvi's `work.verify.get`.
pub(crate) fn get_params(input: &str) -> Result<Value, WorkbenchError> {
    let parsed: GetInput = object_input(input)?;
    if !super::is_record_id(&parsed.id)
        || parsed
            .request_id
            .as_deref()
            .is_some_and(|r| !super::is_record_id(r))
    {
        return Err(invalid(
            "Verification requires valid task and request identities.",
        ));
    }
    Ok(match parsed.request_id {
        Some(request_id) => json!({"item_id": parsed.id, "request_id": request_id}),
        None => json!({"item_id": parsed.id}),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn init_repo() -> tempfile::TempDir {
        let repo = crate::test_support::git_repo();
        std::fs::write(repo.path().join("app.txt"), "v1\n").unwrap();
        crate::test_support::git_in(repo.path(), &["add", "app.txt"]);
        crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "init"]);
        repo
    }

    fn git_out(repo: &Path, args: &[&str]) -> String {
        crate::engine::git_cli::git_text(repo, args)
            .unwrap()
            .trim()
            .to_owned()
    }

    fn passed_record(item: &str, worktree: &Path, head: &str, tree_oid: Option<String>) -> Record {
        Record {
            request_id: "req-1".into(),
            item_id: item.into(),
            state: "settled".into(),
            outcome: "passed".into(),
            worktree: worktree.to_str().unwrap().into(),
            head: head.into(),
            tree_oid,
            ..Record::default()
        }
    }

    #[test]
    fn tree_oid_equivalent_rebased_or_squashed_commit_passes() {
        let repo = init_repo();
        let repo_id = resolve(repo.path().to_str().unwrap()).unwrap().identity;

        // 1. Rebased/amended commit B on a lane with identical tree A^{tree} == B^{tree}.
        let lane_parent = tempfile::tempdir().unwrap();
        let lane = lane_parent.path().join("lane");
        crate::test_support::git_in(
            repo.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lane",
                lane.to_str().unwrap(),
            ],
        );
        std::fs::write(lane.join("feature.txt"), "feat\n").unwrap();
        crate::test_support::git_in(&lane, &["add", "feature.txt"]);
        crate::test_support::git_in(&lane, &["commit", "-q", "-m", "feature A"]);
        let sha_a = git_out(&lane, &["rev-parse", "HEAD"]);
        let tree_a = git_out(&lane, &["rev-parse", "HEAD^{tree}"]);

        // Rebase lane onto an empty commit on main (or amend): SHA changes A -> B, tree identical.
        crate::test_support::git_in(
            repo.path(),
            &["commit", "-q", "--allow-empty", "-m", "main metadata"],
        );
        crate::test_support::git_in(&lane, &["rebase", "-q", "main"]);
        let sha_b = git_out(&lane, &["rev-parse", "HEAD"]);
        assert_ne!(sha_a, sha_b);
        assert_eq!(git_out(&lane, &["rev-parse", "HEAD^{tree}"]), tree_a);

        let rec = passed_record("task-1", &lane, &sha_a, None);
        let gate = judge(
            &rec,
            "task-1",
            &repo_id,
            &current_head,
            &landed_on_default,
            Some(&sha_b),
        );
        assert!(matches!(gate, Gate::Passed(_)), "{gate:?}");

        // 2. Squashed onto default branch with lane removed: B^{tree} == A^{tree} passes.
        crate::test_support::git_in(repo.path(), &["merge", "-q", "--squash", "lane"]);
        crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "squash feature"]);
        let sha_squashed = git_out(repo.path(), &["rev-parse", "HEAD"]);
        assert_ne!(sha_a, sha_squashed);
        assert_eq!(git_out(repo.path(), &["rev-parse", "HEAD^{tree}"]), tree_a);
        crate::test_support::git_in(
            repo.path(),
            &["worktree", "remove", "--force", lane.to_str().unwrap()],
        );

        let rec_with_tree = passed_record("task-1", &lane, &sha_a, Some(tree_a.clone()));
        let gate_squashed = judge(
            &rec_with_tree,
            "task-1",
            &repo_id,
            &current_head,
            &landed_on_default,
            Some(&sha_squashed),
        );
        assert!(
            matches!(gate_squashed, Gate::Passed(_)),
            "{gate_squashed:?}"
        );

        // Also passes when record.tree_oid was omitted and resolved via <record.head>^{tree}.
        let gate_squashed_inferred = judge(
            &rec,
            "task-1",
            &repo_id,
            &current_head,
            &landed_on_default,
            Some(&sha_squashed),
        );
        assert!(
            matches!(gate_squashed_inferred, Gate::Passed(_)),
            "{gate_squashed_inferred:?}"
        );
    }

    #[test]
    fn commit_with_different_tree_returns_held() {
        let repo = init_repo();
        let repo_id = resolve(repo.path().to_str().unwrap()).unwrap().identity;
        let sha_a = git_out(repo.path(), &["rev-parse", "HEAD"]);
        let tree_a = git_out(repo.path(), &["rev-parse", "HEAD^{tree}"]);

        std::fs::write(repo.path().join("app.txt"), "v2\n").unwrap();
        crate::test_support::git_in(repo.path(), &["add", "app.txt"]);
        crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "changed tree C"]);
        let sha_c = git_out(repo.path(), &["rev-parse", "HEAD"]);
        assert_ne!(git_out(repo.path(), &["rev-parse", "HEAD^{tree}"]), tree_a);

        let rec = passed_record("task-1", repo.path(), &sha_a, Some(tree_a));
        let gate = judge(
            &rec,
            "task-1",
            &repo_id,
            &current_head,
            &landed_on_default,
            Some(&sha_c),
        );
        assert!(matches!(gate, Gate::Held(_)), "{gate:?}");
    }

    #[test]
    fn invalid_or_missing_tree_oid_or_commit_fails_closed() {
        let repo = init_repo();
        let repo_id = resolve(repo.path().to_str().unwrap()).unwrap().identity;
        let sha_a = git_out(repo.path(), &["rev-parse", "HEAD"]);

        std::fs::write(repo.path().join("app.txt"), "v2\n").unwrap();
        crate::test_support::git_in(repo.path(), &["add", "app.txt"]);
        crate::test_support::git_in(repo.path(), &["commit", "-q", "-m", "c2"]);
        let sha_b = git_out(repo.path(), &["rev-parse", "HEAD"]);

        // Malformed tree_oid fails closed.
        let bad_tree = passed_record(
            "task-1",
            repo.path(),
            &sha_a,
            Some("not-a-valid-oid".into()),
        );
        let gate = judge(
            &bad_tree,
            "task-1",
            &repo_id,
            &current_head,
            &landed_on_default,
            Some(&sha_b),
        );
        assert!(matches!(gate, Gate::Held(_)), "{gate:?}");

        // Missing commit in record.head fails closed.
        let missing = passed_record("task-1", repo.path(), &"ab".repeat(20), None);
        let gate_missing = judge(
            &missing,
            "task-1",
            &repo_id,
            &current_head,
            &landed_on_default,
            Some(&sha_b),
        );
        assert!(matches!(gate_missing, Gate::Held(_)), "{gate_missing:?}");
    }

    #[test]
    fn tree_equivalent_unlanded_claim_outside_moved_worktree_stays_held() {
        let repo = init_repo();
        let repo_id = resolve(repo.path().to_str().unwrap()).unwrap().identity;

        let lane_parent = tempfile::tempdir().unwrap();
        let lane = lane_parent.path().join("lane");
        crate::test_support::git_in(
            repo.path(),
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "lane",
                lane.to_str().unwrap(),
            ],
        );
        std::fs::write(lane.join("feature.txt"), "feat\n").unwrap();
        crate::test_support::git_in(&lane, &["add", "feature.txt"]);
        crate::test_support::git_in(&lane, &["commit", "-q", "-m", "feature A"]);
        let sha_a = git_out(&lane, &["rev-parse", "HEAD"]);
        let tree_a = git_out(&lane, &["rev-parse", "HEAD^{tree}"]);

        // Amend on an unlanded branch to B with identical tree, then remove the lane.
        crate::test_support::git_in(&lane, &["commit", "-q", "--amend", "-m", "feature B"]);
        let sha_b = git_out(&lane, &["rev-parse", "HEAD"]);
        assert_ne!(sha_a, sha_b);
        assert_eq!(git_out(&lane, &["rev-parse", "HEAD^{tree}"]), tree_a);
        crate::test_support::git_in(
            repo.path(),
            &["worktree", "remove", "--force", lane.to_str().unwrap()],
        );

        // B has identical tree A^{tree} == B^{tree}, but B never landed on main: must hold.
        let rec = passed_record("task-1", &lane, &sha_a, Some(tree_a));
        let gate = judge(
            &rec,
            "task-1",
            &repo_id,
            &current_head,
            &landed_on_default,
            Some(&sha_b),
        );
        assert!(matches!(gate, Gate::Held(_)), "{gate:?}");
    }

    #[test]
    fn cross_task_verdict_cache_accepts_exact_digest_match_and_fails_closed_on_mismatch() {
        let store = Store::open_in_memory().expect("open store");
        let memo = Memo::new();
        let repo_id = "local:/tmp/shared-repo/.git";
        let digest_a = "1".repeat(64);
        let digest_b = "2".repeat(64);
        let digest_changed = "3".repeat(64);

        let rec = Record {
            request_id: "req-task-1".into(),
            item_id: "task-1".into(),
            state: "settled".into(),
            outcome: "passed".into(),
            worktree: "/tmp/shared-repo-lane-1".into(),
            head: "a".repeat(40),
            tree_oid: Some("b".repeat(40)),
            input_digest: None,
            target_digests: BTreeMap::from([
                ("pkg-a".into(), digest_a.clone()),
                ("pkg-b".into(), digest_b.clone()),
            ]),
            toolchain_fingerprint: Some("rustc 1.100.0".into()),
            repository_identity: Some(repo_id.into()),
            criteria: vec![],
            degraded: vec![],
            critic_summary: "all passed".into(),
        };
        store
            .evidence_append(
                EVIDENCE_TYPE,
                Some("task-1"),
                None,
                None,
                &serde_json::to_string(&rec).unwrap(),
            )
            .unwrap();

        // Different task `task-2` with identical target digests hits shared cache.
        let same_digests = BTreeMap::from([
            ("pkg-a".into(), digest_a.clone()),
            ("pkg-b".into(), digest_b.clone()),
        ]);
        let hit = check_with_target_digests(
            &memo,
            &store,
            "task-2",
            repo_id,
            Some(&"c".repeat(40)),
            Some(&same_digests),
        );
        assert!(
            matches!(hit, Gate::Passed(_)),
            "expected cache hit, got {hit:?}"
        );

        // Changing one target's digest fails closed.
        let changed_digests = BTreeMap::from([
            ("pkg-a".into(), digest_changed),
            ("pkg-b".into(), digest_b.clone()),
        ]);
        let miss = check_with_target_digests(
            &memo,
            &store,
            "task-2",
            repo_id,
            Some(&"c".repeat(40)),
            Some(&changed_digests),
        );
        assert!(
            matches!(miss, Gate::Held(_)),
            "expected fail-closed hold, got {miss:?}"
        );

        // Different repository identity fails closed.
        let wrong_repo = check_with_target_digests(
            &memo,
            &store,
            "task-2",
            "local:/tmp/other-repo/.git",
            Some(&"c".repeat(40)),
            Some(&same_digests),
        );
        assert!(
            matches!(wrong_repo, Gate::Held(_)),
            "wrong repo must hold: {wrong_repo:?}"
        );
    }
}
