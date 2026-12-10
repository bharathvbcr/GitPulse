//! Unified internal Git ref lifecycle registry and CAS-safe retention engine.
//!
//! Waylode maintains four internal Git ref namespaces under `refs/gitpulse/`:
//! - `refs/gitpulse/ops/` — pre-operation undo snapshots (7 days, 50 refs)
//! - `refs/gitpulse/turns/` — per-worktree turn checkpoints (7 days, 50 refs per key)
//! - `refs/gitpulse/proposals/` — ODB conflict proposals (7 days, 20 refs per branch hash)
//! - `refs/gitpulse/backups/` — safety backup refs before destructive branch deletion (7 days, 50 refs)
//!
//! # Safety Invariants
//!
//! - **Strict namespace boundary**: Every [`RetentionPolicy`] and every low-level
//!   [`cas_delete_ref`] call refuses any ref or prefix outside `refs/gitpulse/`.
//!   `refs/heads/*`, `refs/tags/*`, and `HEAD` can never be targeted.
//! - **Ref plumbing only**: Uses `git for-each-ref` and
//!   `git update-ref --no-deref --stdin -z` exclusively; never reads or modifies
//!   working trees or indexes.
//! - **CAS concurrency safety**: Every deletion passes the observed OID
//!   (`update <ref>\0<zero_oid>\0<observed_oid>\0`), leaving concurrent overwrites
//!   intact (`CasDeleteOutcome::Moved`) and treating concurrent deletions as
//!   idempotent (`CasDeleteOutcome::AlreadyGone`).
//! - **Bounded execution**: Enforces a wall-clock budget (default 5 seconds) so
//!   write-time pruning never stalls user Git operations.

use crate::engine::git_cli::{git_captured_with_stdin, git_text};
use crate::engine::git_writer::{
    absent_oid_for_len, is_full_oid, repo_mutation_lock, validate_ref_name, MAX_OPS,
    OP_EXPIRY_SECS, OP_REF_PREFIX,
};
use crate::engine::land_proposals::{
    is_full_lowercase_oid, is_valid_proposal_ref, PROPOSAL_MAX_PER_BRANCH, PROPOSAL_REF_PREFIX,
    PROPOSAL_TTL_SECS,
};
use crate::engine::turn_checkpoint::{MAX_TURN_CHECKPOINTS, TURN_EXPIRY_SECS, TURN_REF_PREFIX};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashSet};
use std::path::Path;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Strict root prefix required for every managed internal ref namespace.
pub const INTERNAL_REF_ROOT: &str = "refs/gitpulse/";

/// Default retention window (7 days) shared across registered namespaces.
pub const DEFAULT_TTL_SECS: u64 = 7 * 24 * 3600;

/// Default wall-clock budget for write-time pruning so user operations stay responsive.
pub const DEFAULT_SWEEP_BUDGET: Duration = Duration::from_secs(5);

/// Ref prefix for safety backup refs created before destructive branch deletion.
pub const BACKUPS_REF_PREFIX: &str = "refs/gitpulse/backups/";
/// Maximum retained safety backup refs per repository.
pub const BACKUPS_MAX_KEEP: usize = 50;
/// Retention TTL for safety backup refs (7 days).
pub const BACKUPS_TTL_SECS: u64 = DEFAULT_TTL_SECS;

/// Typed retention policy for an internal `refs/gitpulse/*` namespace.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetentionPolicy {
    /// Namespace prefix; must strictly start with `refs/gitpulse/` and end with `/`.
    pub prefix: String,
    /// Retention TTL in seconds; refs strictly older than `now_unix - ttl_secs` expire.
    pub ttl_secs: u64,
    /// Maximum non-expired refs retained (globally, or per subkey when `group_by_subkey` is true).
    pub max_keep: usize,
    /// When `true`, `max_keep` is enforced independently per first path component
    /// immediately following `prefix`.
    pub group_by_subkey: bool,
}

impl RetentionPolicy {
    /// Creates a new [`RetentionPolicy`] with the given parameters.
    pub fn new(
        prefix: impl Into<String>,
        ttl_secs: u64,
        max_keep: usize,
        group_by_subkey: bool,
    ) -> Self {
        Self {
            prefix: prefix.into(),
            ttl_secs,
            max_keep,
            group_by_subkey,
        }
    }

    /// Validates that this policy strictly targets a sub-namespace under `refs/gitpulse/`.
    ///
    /// Rejects `refs/heads/*`, `refs/tags/*`, `HEAD`, the bare `refs/gitpulse/` root,
    /// traversal sequences (`..`), control characters, whitespace, and invalid Git ref syntax.
    pub fn validate(&self) -> Result<(), CommandError> {
        validate_internal_prefix(&self.prefix)
    }
}

/// Validates that `prefix` is a safe internal namespace strictly beneath `refs/gitpulse/`.
pub fn validate_internal_prefix(prefix: &str) -> Result<(), CommandError> {
    if !prefix.starts_with(INTERNAL_REF_ROOT) {
        return Err(format!(
            "Ref retention policy prefix {prefix:?} must start with {INTERNAL_REF_ROOT:?}"
        )
        .into());
    }
    if !prefix.ends_with('/') {
        return Err(format!("Ref retention policy prefix {prefix:?} must end with '/'").into());
    }
    if prefix.len() <= INTERNAL_REF_ROOT.len() {
        return Err(format!(
            "Ref retention policy prefix {prefix:?} must name a namespace beneath {INTERNAL_REF_ROOT:?}"
        )
        .into());
    }
    if prefix.contains("..")
        || prefix.contains("//")
        || prefix.contains('\0')
        || prefix.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(format!(
            "Ref retention policy prefix {prefix:?} contains forbidden characters"
        )
        .into());
    }
    validate_ref_name(&format!("{prefix}probe"))?;
    Ok(())
}

/// Validates that a concrete ref name is strictly inside `refs/gitpulse/` and `policy_prefix`.
fn validate_internal_ref(ref_name: &str, policy_prefix: Option<&str>) -> Result<(), CommandError> {
    if !ref_name.starts_with(INTERNAL_REF_ROOT) {
        return Err(
            format!("Refusing to delete ref {ref_name:?}: outside {INTERNAL_REF_ROOT:?}").into(),
        );
    }
    if let Some(prefix) = policy_prefix {
        if !ref_name.starts_with(prefix) {
            return Err(format!(
                "Refusing to delete ref {ref_name:?}: outside policy prefix {prefix:?}"
            )
            .into());
        }
    }
    if ref_name.contains("..") || ref_name.contains('\0') {
        return Err(format!("Refusing to delete malformed ref {ref_name:?}").into());
    }
    validate_ref_name(ref_name)?;
    Ok(())
}

/// The four registered internal Git ref namespaces managed by Waylode.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InternalNamespace {
    Ops,
    Turns,
    Proposals,
    Backups,
}

impl InternalNamespace {
    /// Returns all registered internal namespaces in deterministic order.
    pub const fn all() -> [Self; 4] {
        [Self::Ops, Self::Turns, Self::Proposals, Self::Backups]
    }

    /// Returns the typed [`RetentionPolicy`] for this namespace.
    pub fn policy(self) -> RetentionPolicy {
        match self {
            Self::Ops => RetentionPolicy::new(OP_REF_PREFIX, OP_EXPIRY_SECS, MAX_OPS, false),
            Self::Turns => RetentionPolicy::new(
                TURN_REF_PREFIX,
                TURN_EXPIRY_SECS,
                MAX_TURN_CHECKPOINTS,
                true,
            ),
            Self::Proposals => RetentionPolicy::new(
                PROPOSAL_REF_PREFIX,
                PROPOSAL_TTL_SECS,
                PROPOSAL_MAX_PER_BRANCH,
                true,
            ),
            Self::Backups => RetentionPolicy::new(
                BACKUPS_REF_PREFIX,
                BACKUPS_TTL_SECS,
                BACKUPS_MAX_KEEP,
                false,
            ),
        }
    }
}

/// Returns the complete registry of internal ref retention policies.
pub fn registered_policies() -> Vec<RetentionPolicy> {
    InternalNamespace::all()
        .into_iter()
        .map(InternalNamespace::policy)
        .collect()
}

/// Outcome of a single CAS-safe ref deletion.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CasDeleteOutcome {
    /// The ref matched `observed_oid` and was deleted.
    Deleted,
    /// The ref was already absent (e.g. concurrently deleted).
    AlreadyGone,
    /// The ref had moved to a different OID and was left intact.
    Moved,
}

/// Structured report produced by a single namespace prune pass.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PruneReport {
    pub prefix: String,
    pub deleted_expired: usize,
    pub deleted_excess: usize,
    pub kept: usize,
    pub skipped: usize,
    pub cas_conflicts: usize,
    pub already_gone: usize,
    pub timed_out: bool,
}

impl PruneReport {
    /// Total number of refs actually deleted in this pass (expired + over-cap).
    pub fn total_deleted(&self) -> usize {
        self.deleted_expired + self.deleted_excess
    }
}

/// Aggregated report across all registered internal namespaces for one repository.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SweepAllReport {
    pub namespaces: Vec<PruneReport>,
    pub total_deleted: usize,
    pub total_kept: usize,
    pub total_cas_conflicts: usize,
    pub errors: Vec<String>,
}

/// Raw ref record parsed from `git for-each-ref`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RefEntry {
    pub ref_name: String,
    pub oid: String,
    pub object_type: String,
    pub symref: String,
    pub committer_unix: Option<i64>,
}

/// Classification result for a [`RefEntry`] inspected by the pruner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClassifyOutcome {
    /// Ref is ignored (malformed, symbolic, wrong object type, etc.); increments `skipped`.
    Skip,
    /// Ref participates in retention evaluation.
    Keep(Candidate),
}

/// Normalized retention candidate for TTL and count-cap evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    pub ref_name: String,
    pub oid: String,
    /// Subkey used when `RetentionPolicy::group_by_subkey` is `true`.
    pub subkey: Option<String>,
    /// Unix timestamp (seconds) for TTL expiry. `None` skips TTL expiry while keeping count-cap ordering.
    pub timestamp_secs: Option<i64>,
    /// Primary ordering key for count-cap eviction (higher = newer = kept first).
    pub sort_key: i64,
}

/// Execution options for a single prune pass.
#[derive(Debug, Clone)]
pub struct PruneOptions<'a> {
    /// Current wall-clock unix timestamp in seconds.
    pub now_unix: i64,
    /// Exact ref names that must never be evicted (e.g. the ref just written).
    pub protected_refs: &'a [&'a str],
    /// When `Some(subkey)`, count-cap eviction only runs on that subkey while
    /// TTL expiry still evaluates all candidates under `policy.prefix`.
    pub cap_only_subkey: Option<&'a str>,
    /// Wall-clock time budget for this pass.
    pub budget: Duration,
}

impl<'a> PruneOptions<'a> {
    /// Constructs default options with the 5-second budget and no protected refs.
    pub fn at(now_unix: i64) -> Self {
        Self {
            now_unix,
            protected_refs: &[],
            cap_only_subkey: None,
            budget: DEFAULT_SWEEP_BUDGET,
        }
    }
}

/// Current unix timestamp in seconds.
pub fn now_unix_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or(Duration::ZERO)
        .as_secs() as i64
}

/// Lists refs under `prefix` using `git for-each-ref` ref plumbing only.
pub fn list_refs(repo: &Path, prefix: &str) -> Result<Vec<RefEntry>, CommandError> {
    validate_internal_prefix(prefix)?;
    let raw = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)%00%(objecttype)%00%(symref)%00%(committerdate:unix)",
            prefix,
        ],
    )?;
    let mut entries = Vec::new();
    for line in raw.lines() {
        if line.is_empty() {
            continue;
        }
        let mut parts = line.split('\0');
        let ref_name = parts.next().unwrap_or_default().to_string();
        let oid = parts.next().unwrap_or_default().trim().to_string();
        let object_type = parts.next().unwrap_or_default().trim().to_string();
        let symref = parts.next().unwrap_or_default().trim().to_string();
        let committer_unix = parts.next().unwrap_or_default().trim().parse::<i64>().ok();
        entries.push(RefEntry {
            ref_name,
            oid,
            object_type,
            symref,
            committer_unix,
        });
    }
    Ok(entries)
}

/// Reads a single exact ref's OID via `git for-each-ref` without dereferencing symrefs.
fn read_exact_ref_oid(repo: &Path, ref_name: &str) -> Result<Option<String>, CommandError> {
    let raw = git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)%00%(objectname)",
            ref_name,
        ],
    )?;
    for line in raw.lines() {
        if let Some((name, oid)) = line.split_once('\0') {
            if name == ref_name {
                return Ok(Some(oid.trim().to_string()));
            }
        }
    }
    Ok(None)
}

/// CAS-safe deletion of a single internal ref (`refs/gitpulse/*`) using
/// `git update-ref --no-deref --stdin -z` (`OldOID = observed_oid, NewOID = ZeroOID`).
///
/// Leaves concurrent overwrites intact (`CasDeleteOutcome::Moved`) and treats
/// concurrent deletions as idempotent (`CasDeleteOutcome::AlreadyGone`).
pub fn cas_delete_ref(
    repo: &Path,
    ref_name: &str,
    observed_oid: &str,
) -> Result<CasDeleteOutcome, CommandError> {
    validate_internal_ref(ref_name, None)?;
    if !is_full_oid(observed_oid) {
        return Err(format!("Refusing CAS delete with invalid OID {observed_oid:?}").into());
    }
    let zero_oid = absent_oid_for_len(observed_oid.len());
    let stdin = format!("update {ref_name}\0{zero_oid}\0{observed_oid}\0");
    let run = git_captured_with_stdin(
        repo,
        &["update-ref", "--no-deref", "--stdin", "-z"],
        stdin.as_bytes(),
    )?
    .require_complete("git update-ref --no-deref --stdin -z")?;
    if run.success {
        return Ok(CasDeleteOutcome::Deleted);
    }
    match read_exact_ref_oid(repo, ref_name) {
        Ok(None) => Ok(CasDeleteOutcome::AlreadyGone),
        Ok(Some(current_oid)) if current_oid != observed_oid => Ok(CasDeleteOutcome::Moved),
        Ok(Some(_)) => Err(format!(
            "Failed deleting ref {ref_name}: {}",
            String::from_utf8_lossy(&run.stderr).trim()
        )
        .into()),
        Err(_) => Ok(CasDeleteOutcome::Moved),
    }
}

/// Extracts the first path component immediately after `prefix`, if a nested `/` exists.
fn extract_subkey(ref_name: &str, prefix: &str) -> Option<String> {
    let rest = ref_name.strip_prefix(prefix)?;
    let (subkey, _) = rest.split_once('/')?;
    if subkey.is_empty() {
        None
    } else {
        Some(subkey.to_string())
    }
}

/// Default classifier for commit refs under a `refs/gitpulse/*` prefix using `committerdate:unix`.
pub fn default_classifier(policy: &RetentionPolicy, entry: RefEntry) -> ClassifyOutcome {
    if !entry.symref.is_empty()
        || entry.object_type != "commit"
        || !is_full_lowercase_oid(&entry.oid)
    {
        return ClassifyOutcome::Skip;
    }
    let Some(committer_unix) = entry.committer_unix else {
        return ClassifyOutcome::Skip;
    };
    let subkey = if policy.group_by_subkey {
        let Some(k) = extract_subkey(&entry.ref_name, &policy.prefix) else {
            return ClassifyOutcome::Skip;
        };
        Some(k)
    } else {
        None
    };
    ClassifyOutcome::Keep(Candidate {
        ref_name: entry.ref_name,
        oid: entry.oid,
        subkey,
        timestamp_secs: Some(committer_unix),
        sort_key: committer_unix,
    })
}

/// Parses the creation unix timestamp embedded in `refs/gitpulse/backups/<branch>-<ts>`,
/// falling back to `committer_unix` for any legacy ref without a numeric `-<ts>` suffix.
pub fn parse_backup_timestamp_secs(ref_name: &str, committer_unix: Option<i64>) -> Option<i64> {
    let suffix = ref_name.strip_prefix(BACKUPS_REF_PREFIX)?;
    if let Some((_, ts_str)) = suffix.rsplit_once('-') {
        if !ts_str.is_empty() && ts_str.bytes().all(|b| b.is_ascii_digit()) {
            if let Ok(ts) = ts_str.parse::<i64>() {
                return Some(ts);
            }
        }
    }
    committer_unix
}

/// Classifier for `refs/gitpulse/backups/<branch>-<ts>` refs.
fn backup_classifier(entry: RefEntry) -> ClassifyOutcome {
    if !entry.symref.is_empty()
        || !entry.ref_name.starts_with(BACKUPS_REF_PREFIX)
        || !is_full_oid(&entry.oid)
    {
        return ClassifyOutcome::Skip;
    }
    let Some(ts) = parse_backup_timestamp_secs(&entry.ref_name, entry.committer_unix) else {
        return ClassifyOutcome::Skip;
    };
    ClassifyOutcome::Keep(Candidate {
        ref_name: entry.ref_name,
        oid: entry.oid,
        subkey: None,
        timestamp_secs: Some(ts),
        sort_key: ts,
    })
}

/// Classifier for `refs/gitpulse/proposals/<hash16>/<source_oid>` refs.
pub(crate) fn proposal_classifier(entry: RefEntry) -> ClassifyOutcome {
    if !entry.symref.is_empty()
        || entry.object_type != "commit"
        || !is_valid_proposal_ref(&entry.ref_name)
        || !is_full_lowercase_oid(&entry.oid)
    {
        return ClassifyOutcome::Skip;
    }
    let Some(committer_unix) = entry.committer_unix else {
        return ClassifyOutcome::Skip;
    };
    let subkey = extract_subkey(&entry.ref_name, PROPOSAL_REF_PREFIX);
    ClassifyOutcome::Keep(Candidate {
        ref_name: entry.ref_name,
        oid: entry.oid,
        subkey,
        timestamp_secs: Some(committer_unix),
        sort_key: committer_unix,
    })
}

/// Prunes refs matching `policy` using a custom classifier (preserving each namespace's
/// timestamp parsing and validation semantics) and CAS-safe deletion.
pub fn prune_with_classifier<F>(
    repo: &Path,
    policy: &RetentionPolicy,
    opts: &PruneOptions<'_>,
    classifier: F,
) -> Result<PruneReport, CommandError>
where
    F: FnMut(RefEntry) -> ClassifyOutcome,
{
    prune_with_classifier_and_hook(repo, policy, opts, classifier, |_, _| {})
}

/// Same as [`prune_with_classifier`] with a test hook invoked right before each CAS delete.
pub(crate) fn prune_with_classifier_and_hook<F, H>(
    repo: &Path,
    policy: &RetentionPolicy,
    opts: &PruneOptions<'_>,
    mut classifier: F,
    mut before_delete: H,
) -> Result<PruneReport, CommandError>
where
    F: FnMut(RefEntry) -> ClassifyOutcome,
    H: FnMut(&str, &str),
{
    policy.validate()?;
    let deadline = Instant::now() + opts.budget;
    let protected: HashSet<&str> = opts.protected_refs.iter().copied().collect();

    let entries = list_refs(repo, &policy.prefix)?;
    let mut report = PruneReport {
        prefix: policy.prefix.clone(),
        ..PruneReport::default()
    };
    let mut survivors: Vec<Candidate> = Vec::new();

    // Phase 1: TTL expiry across all classified candidates under `policy.prefix`.
    for entry in entries {
        let candidate = match classifier(entry) {
            ClassifyOutcome::Skip => {
                report.skipped += 1;
                continue;
            }
            ClassifyOutcome::Keep(c) => c,
        };
        let is_protected = protected.contains(candidate.ref_name.as_str());
        let expired = !is_protected
            && candidate.timestamp_secs.is_some_and(|ts| {
                opts.now_unix > ts && (opts.now_unix - ts) as u64 > policy.ttl_secs
            });
        if expired {
            if Instant::now() >= deadline {
                report.timed_out = true;
                survivors.push(candidate);
                continue;
            }
            validate_internal_ref(&candidate.ref_name, Some(&policy.prefix))?;
            before_delete(&candidate.ref_name, &candidate.oid);
            match cas_delete_ref(repo, &candidate.ref_name, &candidate.oid)? {
                CasDeleteOutcome::Deleted => report.deleted_expired += 1,
                CasDeleteOutcome::AlreadyGone => report.already_gone += 1,
                CasDeleteOutcome::Moved => report.cas_conflicts += 1,
            }
        } else {
            survivors.push(candidate);
        }
    }

    // Phase 2: Count cap (globally or per subkey).
    let mut groups: BTreeMap<String, Vec<Candidate>> = BTreeMap::new();
    for candidate in survivors {
        let group_key = if policy.group_by_subkey {
            candidate.subkey.clone().unwrap_or_default()
        } else {
            String::new()
        };
        groups.entry(group_key).or_default().push(candidate);
    }

    for (group_key, mut group) in groups {
        if let Some(only_subkey) = opts.cap_only_subkey {
            if group_key != only_subkey {
                report.kept += group.len();
                continue;
            }
        }
        // Sort newest-first so the first `max_keep` items are retained.
        group.sort_by(|a, b| {
            b.sort_key
                .cmp(&a.sort_key)
                .then_with(|| b.oid.cmp(&a.oid))
                .then_with(|| a.ref_name.cmp(&b.ref_name))
        });

        let keep_count = policy.max_keep.min(group.len());
        if group.len() <= keep_count {
            report.kept += group.len();
            continue;
        }

        // Partition into kept vs excess, ensuring protected refs are never evicted.
        let excess_needed = group.len() - keep_count;
        let mut to_delete: Vec<Candidate> = Vec::new();
        let mut kept_in_group = 0usize;

        // Walk from oldest to newest so the oldest unprotected refs are evicted first.
        for candidate in group.into_iter().rev() {
            if to_delete.len() < excess_needed && !protected.contains(candidate.ref_name.as_str()) {
                to_delete.push(candidate);
            } else {
                kept_in_group += 1;
            }
        }
        report.kept += kept_in_group;

        // Evict in newest-of-excess or oldest-first? Keep deterministic order.
        for excess in to_delete {
            if Instant::now() >= deadline {
                report.timed_out = true;
                report.kept += 1;
                continue;
            }
            validate_internal_ref(&excess.ref_name, Some(&policy.prefix))?;
            before_delete(&excess.ref_name, &excess.oid);
            match cas_delete_ref(repo, &excess.ref_name, &excess.oid)? {
                CasDeleteOutcome::Deleted => report.deleted_excess += 1,
                CasDeleteOutcome::AlreadyGone => report.already_gone += 1,
                CasDeleteOutcome::Moved => report.cas_conflicts += 1,
            }
        }
    }

    Ok(report)
}

/// Prunes refs for a [`RetentionPolicy`] using the default commit-date classifier.
pub fn prune_policy(
    repo: &Path,
    policy: &RetentionPolicy,
    opts: &PruneOptions<'_>,
) -> Result<PruneReport, CommandError> {
    prune_with_classifier(repo, policy, opts, |entry| {
        default_classifier(policy, entry)
    })
}

/// Best-effort write-time or scheduled sweep of `refs/gitpulse/backups/` using the
/// registered backups policy (7 days, 50 refs, 5-second budget).
pub fn sweep_backup_refs(
    repo: &Path,
    now_unix: i64,
    protected_ref: Option<&str>,
) -> Result<PruneReport, CommandError> {
    let policy = InternalNamespace::Backups.policy();
    let protected_slice: [&str; 1];
    let protected_refs: &[&str] = match protected_ref {
        Some(r) => {
            protected_slice = [r];
            &protected_slice
        }
        None => &[],
    };
    let opts = PruneOptions {
        now_unix,
        protected_refs,
        cap_only_subkey: None,
        budget: DEFAULT_SWEEP_BUDGET,
    };
    prune_with_classifier(repo, &policy, &opts, backup_classifier)
}

/// Sweeps all four registered internal ref namespaces (`ops/`, `turns/`, `proposals/`,
/// `backups/`) for `repo` using each namespace's registered policy, timestamp parser,
/// and locking semantics.
///
/// Failures in one namespace are recorded in [`SweepAllReport::errors`] and logged
/// without aborting the remaining namespaces.
pub fn sweep_all_registered(repo: &Path, now_unix: i64) -> SweepAllReport {
    let mut summary = SweepAllReport::default();

    for ns in InternalNamespace::all() {
        let policy = ns.policy();
        let res: Result<PruneReport, CommandError> = match ns {
            InternalNamespace::Ops => {
                let lock = repo_mutation_lock(repo);
                let _guard = lock
                    .lock()
                    .unwrap_or_else(std::sync::PoisonError::into_inner);
                crate::engine::git_writer::prune_op_snapshots_report_locked(
                    repo,
                    now_unix,
                    policy.max_keep,
                    policy.ttl_secs,
                    None,
                )
            }
            InternalNamespace::Turns => crate::engine::turn_checkpoint::prune_all_keys(
                repo,
                now_unix,
                policy.ttl_secs,
                policy.max_keep,
            ),
            InternalNamespace::Proposals => {
                let opts = PruneOptions::at(now_unix);
                prune_with_classifier(repo, &policy, &opts, proposal_classifier)
            }
            InternalNamespace::Backups => sweep_backup_refs(repo, now_unix, None),
        };

        match res {
            Ok(report) => {
                summary.total_deleted += report.total_deleted();
                summary.total_kept += report.kept;
                summary.total_cas_conflicts += report.cas_conflicts;
                if report.total_deleted() > 0 || report.cas_conflicts > 0 || report.timed_out {
                    log::info!(
                        target: "ref_retention",
                        "swept {}: deleted_expired={} deleted_excess={} kept={} cas_conflicts={} already_gone={} timed_out={}",
                        report.prefix,
                        report.deleted_expired,
                        report.deleted_excess,
                        report.kept,
                        report.cas_conflicts,
                        report.already_gone,
                        report.timed_out
                    );
                }
                summary.namespaces.push(report);
            }
            Err(err) => {
                let msg = format!("{}: {}", policy.prefix, err.message());
                log::warn!(target: "ref_retention", "failed to sweep {}: {}", policy.prefix, err.message());
                summary.errors.push(msg);
            }
        }
    }

    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_in;
    use tempfile::TempDir;

    fn init_repo() -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new().expect("tempdir");
        let repo = dir.path().to_path_buf();
        git_in(&repo, &["init", "-b", "main"]);
        git_in(&repo, &["config", "user.name", "Test"]);
        git_in(&repo, &["config", "user.email", "test@example.com"]);
        std::fs::write(repo.join("README.md"), "hello\n").unwrap();
        git_in(&repo, &["add", "README.md"]);
        git_in(&repo, &["commit", "-m", "initial"]);
        (dir, repo)
    }

    fn make_commit_at(repo: &Path, msg: &str, unix_ts: i64) -> String {
        let tree = git_text(repo, &["rev-parse", "HEAD^{tree}"])
            .expect("rev-parse tree")
            .trim()
            .to_string();
        let parent = git_text(repo, &["rev-parse", "HEAD"])
            .expect("rev-parse HEAD")
            .trim()
            .to_string();
        let date = format!("{unix_ts} +0000");
        let out = std::process::Command::new("git")
            .current_dir(repo)
            .env("GIT_AUTHOR_NAME", "Test")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_DATE", &date)
            .args(["commit-tree", &tree, "-p", &parent, "-m", msg])
            .output()
            .expect("commit-tree");
        assert!(
            out.status.success(),
            "commit-tree failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_string()
    }

    fn ref_exists(repo: &Path, ref_name: &str) -> bool {
        let out = git_text(repo, &["for-each-ref", "--format=%(refname)", ref_name])
            .expect("for-each-ref");
        out.lines().any(|l| l.trim() == ref_name)
    }

    #[test]
    fn rejects_prefixes_outside_refs_gitpulse() {
        for bad in [
            "refs/heads/",
            "refs/tags/",
            "HEAD",
            "refs/remotes/origin/",
            "refs/gitpulse/",
            "refs/gitpulse/ops",
            "refs/gitpulse/../heads/",
            "refs/gitpulse//ops/",
            "refs/gitpulse/ops \n/",
        ] {
            let policy = RetentionPolicy::new(bad, 60, 10, false);
            assert!(
                policy.validate().is_err(),
                "expected policy prefix {bad:?} to be rejected"
            );
        }

        let (_dir, repo) = init_repo();
        let head_oid = git_text(&repo, &["rev-parse", "HEAD"])
            .expect("rev-parse HEAD")
            .trim()
            .to_string();
        assert!(cas_delete_ref(&repo, "refs/heads/main", &head_oid).is_err());
        assert!(cas_delete_ref(&repo, "HEAD", &head_oid).is_err());
        assert!(ref_exists(&repo, "refs/heads/main"));
    }

    #[test]
    fn registry_contains_all_four_internal_namespaces_with_expected_limits() {
        let policies = registered_policies();
        assert_eq!(policies.len(), 4);
        for p in &policies {
            p.validate().expect("registered policy must be valid");
            assert_eq!(p.ttl_secs, 7 * 24 * 3600);
        }
        assert_eq!(
            InternalNamespace::Ops.policy(),
            RetentionPolicy::new("refs/gitpulse/ops/", 7 * 24 * 3600, 50, false)
        );
        assert_eq!(
            InternalNamespace::Turns.policy(),
            RetentionPolicy::new("refs/gitpulse/turns/", 7 * 24 * 3600, 50, true)
        );
        assert_eq!(
            InternalNamespace::Proposals.policy(),
            RetentionPolicy::new("refs/gitpulse/proposals/", 7 * 24 * 3600, 20, true)
        );
        assert_eq!(
            InternalNamespace::Backups.policy(),
            RetentionPolicy::new("refs/gitpulse/backups/", 7 * 24 * 3600, 50, false)
        );
    }

    #[test]
    fn enforces_ttl_expiry_and_global_count_cap() {
        let (_dir, repo) = init_repo();
        let now = 1_750_000_000i64;
        let ttl = 3600u64;

        // 2 expired refs, 4 fresh refs; max_keep = 2.
        let c_exp1 = make_commit_at(&repo, "exp1", now - 7200);
        let c_exp2 = make_commit_at(&repo, "exp2", now - 3601);
        let c_edge = make_commit_at(&repo, "edge", now - 3600); // exact boundary: NOT expired
        let c_f1 = make_commit_at(&repo, "f1", now - 300);
        let c_f2 = make_commit_at(&repo, "f2", now - 200);
        let c_f3 = make_commit_at(&repo, "f3", now - 100);

        for (name, oid) in [
            ("refs/gitpulse/testns/exp1", &c_exp1),
            ("refs/gitpulse/testns/exp2", &c_exp2),
            ("refs/gitpulse/testns/edge", &c_edge),
            ("refs/gitpulse/testns/f1", &c_f1),
            ("refs/gitpulse/testns/f2", &c_f2),
            ("refs/gitpulse/testns/f3", &c_f3),
        ] {
            git_in(&repo, &["update-ref", name, oid]);
        }

        let policy = RetentionPolicy::new("refs/gitpulse/testns/", ttl, 2, false);
        let report = prune_policy(&repo, &policy, &PruneOptions::at(now)).expect("prune");
        assert_eq!(report.deleted_expired, 2);
        assert_eq!(report.deleted_excess, 2);
        assert_eq!(report.kept, 2);
        assert!(!ref_exists(&repo, "refs/gitpulse/testns/exp1"));
        assert!(!ref_exists(&repo, "refs/gitpulse/testns/exp2"));
        assert!(!ref_exists(&repo, "refs/gitpulse/testns/edge"));
        assert!(!ref_exists(&repo, "refs/gitpulse/testns/f1"));
        assert!(ref_exists(&repo, "refs/gitpulse/testns/f2"));
        assert!(ref_exists(&repo, "refs/gitpulse/testns/f3"));
        assert!(ref_exists(&repo, "refs/heads/main"));
    }

    #[test]
    fn enforces_per_subkey_count_cap_independently() {
        let (_dir, repo) = init_repo();
        let now = 1_750_000_000i64;

        for (key, count) in [("key-a", 4usize), ("key-b", 3usize)] {
            for i in 0..count {
                let c = make_commit_at(&repo, &format!("{key}-{i}"), now - 100 + i as i64);
                git_in(
                    &repo,
                    &[
                        "update-ref",
                        &format!("refs/gitpulse/grouped/{key}/{i}"),
                        &c,
                    ],
                );
            }
        }

        let policy = RetentionPolicy::new("refs/gitpulse/grouped/", 3600, 2, true);
        let report = prune_policy(&repo, &policy, &PruneOptions::at(now)).expect("prune");
        assert_eq!(report.deleted_expired, 0);
        assert_eq!(report.deleted_excess, 3); // 2 from key-a, 1 from key-b
        assert_eq!(report.kept, 4); // 2 per key

        assert!(!ref_exists(&repo, "refs/gitpulse/grouped/key-a/0"));
        assert!(!ref_exists(&repo, "refs/gitpulse/grouped/key-a/1"));
        assert!(ref_exists(&repo, "refs/gitpulse/grouped/key-a/2"));
        assert!(ref_exists(&repo, "refs/gitpulse/grouped/key-a/3"));
        assert!(!ref_exists(&repo, "refs/gitpulse/grouped/key-b/0"));
        assert!(ref_exists(&repo, "refs/gitpulse/grouped/key-b/1"));
        assert!(ref_exists(&repo, "refs/gitpulse/grouped/key-b/2"));
    }

    #[test]
    fn preserves_protected_ref_even_when_expired_or_over_cap() {
        let (_dir, repo) = init_repo();
        let now = 1_750_000_000i64;

        let c_old = make_commit_at(&repo, "old", now - 99_999);
        let c_new1 = make_commit_at(&repo, "new1", now - 20);
        let c_new2 = make_commit_at(&repo, "new2", now - 10);

        let protected_ref = "refs/gitpulse/prot/active";
        git_in(&repo, &["update-ref", protected_ref, &c_old]);
        git_in(&repo, &["update-ref", "refs/gitpulse/prot/n1", &c_new1]);
        git_in(&repo, &["update-ref", "refs/gitpulse/prot/n2", &c_new2]);

        let policy = RetentionPolicy::new("refs/gitpulse/prot/", 60, 1, false);
        let opts = PruneOptions {
            now_unix: now,
            protected_refs: &[protected_ref],
            cap_only_subkey: None,
            budget: DEFAULT_SWEEP_BUDGET,
        };
        let report = prune_policy(&repo, &policy, &opts).expect("prune");
        assert!(
            ref_exists(&repo, protected_ref),
            "protected ref must never be deleted"
        );
        assert_eq!(report.deleted_expired, 0);
        assert_eq!(report.deleted_excess, 2);
        assert_eq!(report.kept, 1);
    }

    #[test]
    fn handles_cas_overwrite_and_concurrent_deletion_races() {
        let (_dir, repo) = init_repo();
        let now = 1_750_000_000i64;

        let c1 = make_commit_at(&repo, "c1", now - 7200);
        let c2 = make_commit_at(&repo, "c2", now - 7200);
        let c_fresh = make_commit_at(&repo, "fresh", now);

        let ref_moved = "refs/gitpulse/cas/moved";
        let ref_gone = "refs/gitpulse/cas/gone";
        git_in(&repo, &["update-ref", ref_moved, &c1]);
        git_in(&repo, &["update-ref", ref_gone, &c2]);

        let policy = RetentionPolicy::new("refs/gitpulse/cas/", 60, 10, false);
        let opts = PruneOptions::at(now);
        let report = prune_with_classifier_and_hook(
            &repo,
            &policy,
            &opts,
            |e| default_classifier(&policy, e),
            |ref_name, _observed_oid| {
                if ref_name == ref_moved {
                    // Concurrent writer updates ref_moved to a brand-new OID.
                    git_in(&repo, &["update-ref", ref_moved, &c_fresh]);
                } else if ref_name == ref_gone {
                    // Concurrent sweeper deletes ref_gone first.
                    git_in(&repo, &["update-ref", "-d", ref_gone]);
                }
            },
        )
        .expect("prune with race hook");

        assert_eq!(report.cas_conflicts, 1);
        assert_eq!(report.already_gone, 1);
        assert_eq!(report.deleted_expired, 0);
        // The concurrently overwritten ref must still point to c_fresh!
        let current = git_text(&repo, &["rev-parse", ref_moved])
            .expect("rev-parse moved")
            .trim()
            .to_string();
        assert_eq!(current, c_fresh);
        assert!(!ref_exists(&repo, ref_gone));
    }

    #[test]
    fn backup_refs_age_by_ref_timestamp_not_commit_date() {
        let (_dir, repo) = init_repo();
        let now = 1_750_000_000i64;
        // Commit is 90 days old, but backup ref was created 10 seconds ago.
        let ancient_commit = make_commit_at(&repo, "ancient", now - 90 * 86400);
        let fresh_backup = format!("refs/gitpulse/backups/old-branch-{}", now - 10);
        let expired_backup = format!(
            "refs/gitpulse/backups/stale-branch-{}",
            now - (BACKUPS_TTL_SECS as i64) - 60
        );
        git_in(&repo, &["update-ref", &fresh_backup, &ancient_commit]);
        git_in(&repo, &["update-ref", &expired_backup, &ancient_commit]);

        let report = sweep_backup_refs(&repo, now, None).expect("sweep backups");
        assert_eq!(report.deleted_expired, 1);
        assert_eq!(report.kept, 1);
        assert!(ref_exists(&repo, &fresh_backup));
        assert!(!ref_exists(&repo, &expired_backup));
    }

    #[test]
    fn sweep_all_registered_sweeps_all_four_namespaces_and_preserves_active_branches() {
        let (_dir, repo) = init_repo();
        let now = 1_750_000_000i64;
        let old_ts = now - (DEFAULT_TTL_SECS as i64) - 120;
        let fresh_ts = now - 30;

        let c_old = make_commit_at(&repo, "old", old_ts);
        let c_fresh = make_commit_at(&repo, "fresh", fresh_ts);

        // 1. ops/ — expired payload commit + fresh payload commit
        let expired_op_msg = format!(
            "{{\"v\":1,\"seq\":1,\"created_at\":{old_ts},\"command\":\"test\",\"head_ref\":\"refs/heads/main\",\"head_oid\":\"{c_old}\",\"stash_oid\":null,\"refs\":[]}}"
        );
        let fresh_op_msg = format!(
            "{{\"v\":1,\"seq\":2,\"created_at\":{fresh_ts},\"command\":\"test\",\"head_ref\":\"refs/heads/main\",\"head_oid\":\"{c_fresh}\",\"stash_oid\":null,\"refs\":[]}}"
        );
        let op_old_oid = make_commit_at(&repo, &expired_op_msg, old_ts);
        let op_fresh_oid = make_commit_at(&repo, &fresh_op_msg, fresh_ts);
        git_in(&repo, &["update-ref", "refs/gitpulse/ops/1", &op_old_oid]);
        git_in(&repo, &["update-ref", "refs/gitpulse/ops/2", &op_fresh_oid]);

        // 2. turns/ — expired stamp + fresh stamp under a valid 16-hex key
        let old_turn_ref = format!("refs/gitpulse/turns/0123456789abcdef/{:016}", old_ts * 1000);
        let fresh_turn_ref = format!(
            "refs/gitpulse/turns/0123456789abcdef/{:016}",
            fresh_ts * 1000
        );
        git_in(&repo, &["update-ref", &old_turn_ref, &c_old]);
        git_in(&repo, &["update-ref", &fresh_turn_ref, &c_fresh]);

        // 3. proposals/ — expired proposal + fresh proposal
        let old_prop_ref = format!("refs/gitpulse/proposals/0123456789abcdef/{c_old}");
        let fresh_prop_ref = format!("refs/gitpulse/proposals/0123456789abcdef/{c_fresh}");
        git_in(&repo, &["update-ref", &old_prop_ref, &c_old]);
        git_in(&repo, &["update-ref", &fresh_prop_ref, &c_fresh]);

        // 4. backups/ — expired backup + fresh backup
        let old_backup_ref = format!("refs/gitpulse/backups/old-branch-{old_ts}");
        let fresh_backup_ref = format!("refs/gitpulse/backups/new-branch-{fresh_ts}");
        git_in(&repo, &["update-ref", &old_backup_ref, &c_old]);
        git_in(&repo, &["update-ref", &fresh_backup_ref, &c_fresh]);

        let summary = sweep_all_registered(&repo, now);
        assert!(summary.errors.is_empty(), "errors: {:?}", summary.errors);
        assert_eq!(summary.namespaces.len(), 4);
        assert_eq!(summary.total_deleted, 4);
        assert_eq!(summary.total_kept, 4);

        assert!(!ref_exists(&repo, "refs/gitpulse/ops/1"));
        assert!(ref_exists(&repo, "refs/gitpulse/ops/2"));
        assert!(!ref_exists(&repo, &old_turn_ref));
        assert!(ref_exists(&repo, &fresh_turn_ref));
        assert!(!ref_exists(&repo, &old_prop_ref));
        assert!(ref_exists(&repo, &fresh_prop_ref));
        assert!(!ref_exists(&repo, &old_backup_ref));
        assert!(ref_exists(&repo, &fresh_backup_ref));
        assert!(ref_exists(&repo, "refs/heads/main"));
    }
}
