//! Standalone local collision check and installable git `pre-push` gate.
//!
//! Used by agents without native `PreToolUse` edit hooks (Codex, Gemini CLI,
//! OpenCode) and by any developer wanting a deterministic local `pre-push`
//! barrier. Runs strictly against local Git state (`git status`, `git diff-tree`,
//! quarantined `merge-tree`), `file-claims.jsonl`, and `lanes/claims.json` with
//! zero network calls.
//!
//! The installer can also put the secret scan of [`super::git_hooks`] in the
//! same hook folder, when the person asks for it.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};

use super::git_hooks;
use crate::engine::git_cli::{git_captured_with_stdin_timeout, resolve_git_common_dir};
use crate::engine::git_reader::default_base;
use crate::insights::claims::{self, ClaimSource};
use crate::insights::merge_conflicts::{self, CommittedPathDivergence};
use crate::insights::{self, same_path};
use crate::repository_trust::TrustedRepoRoot;
use crate::workbench::claude_hook::{self, Asked};

/// Default wall-clock budget for a standalone CLI / `pre-push` collision check.
pub const DEFAULT_PRE_PUSH_BUDGET: Duration = Duration::from_secs(10);

const HOOK_MARKER_START: &str = "# >>> waylode-collision-guard pre-push >>>";
const HOOK_MARKER_END: &str = "# <<< waylode-collision-guard pre-push <<<";

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct UncommittedConflictItem {
    pub path: String,
    pub worktrees: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DeclaredClaimItem {
    pub path: String,
    pub run_id: String,
    pub worktree: String,
    pub session_id: Option<String>,
    pub claimed_symbols: Vec<String>,
}

/// Complete, structured result of a local collision + claim + committed-divergence scan.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct CollisionCheckReport {
    pub ok: bool,
    pub clean: bool,
    pub repo_root: String,
    pub incomplete_reasons: Vec<String>,
    pub uncommitted_conflicts: Vec<UncommittedConflictItem>,
    pub declared_claim_conflicts: Vec<DeclaredClaimItem>,
    pub committed_divergences: Vec<CommittedPathDivergence>,
}

impl CollisionCheckReport {
    /// Exit code contract for `waylode-hook check-collisions` / `pre-push`:
    /// - `0`: complete scan, zero conflicts.
    /// - `1`: one or more active conflicts (uncommitted, declared/symbol claim, or committed divergence).
    /// - `2`: scan was incomplete or failed (never a silent clean pass).
    pub fn exit_code(&self) -> i32 {
        if !self.uncommitted_conflicts.is_empty()
            || !self.declared_claim_conflicts.is_empty()
            || !self.committed_divergences.is_empty()
        {
            return 1;
        }
        if !self.ok {
            return 2;
        }
        0
    }

    /// Formats an actionable, human-readable summary for terminal / git hook output.
    pub fn format_human(&self) -> String {
        if self.clean && self.ok {
            return format!("waylode collision check: CLEAN ({})\n", self.repo_root);
        }

        let mut out = String::new();
        out.push_str(&format!(
            "waylode collision check: BLOCKED ({})\n",
            self.repo_root
        ));

        if !self.uncommitted_conflicts.is_empty() {
            out.push_str("\nUncommitted sibling worktree conflicts:\n");
            for item in &self.uncommitted_conflicts {
                out.push_str(&format!(
                    "  - {} [worktrees: {}]\n",
                    item.path,
                    item.worktrees.join(", ")
                ));
            }
        }

        if !self.declared_claim_conflicts.is_empty() {
            out.push_str("\nActive cross-worktree declared / symbol claims:\n");
            for item in &self.declared_claim_conflicts {
                out.push_str(&format!(
                    "  - {} [claimed by {} in {}]",
                    item.path, item.run_id, item.worktree
                ));
                if !item.claimed_symbols.is_empty() {
                    out.push_str(&format!(" [symbols: {}]", item.claimed_symbols.join(", ")));
                }
                out.push('\n');
            }
        }

        if !self.committed_divergences.is_empty() {
            out.push_str("\nCommitted-but-unmerged sibling branch divergence:\n");
            for item in &self.committed_divergences {
                let branch = if item.branch.is_empty() {
                    "detached HEAD"
                } else {
                    &item.branch
                };
                let kind = if item.merge_conflict {
                    "merge-tree conflict"
                } else {
                    "overlapping committed paths"
                };
                out.push_str(&format!(
                    "  - {} [branch {}] ({kind}): {}\n",
                    item.worktree,
                    branch,
                    if item.paths.is_empty() {
                        "(tree conflict)".to_string()
                    } else {
                        item.paths.join(", ")
                    }
                ));
            }
        }

        if !self.incomplete_reasons.is_empty() {
            out.push_str("\nIncomplete scan warnings (not a clean pass):\n");
            for reason in &self.incomplete_reasons {
                out.push_str(&format!("  - {reason}\n"));
            }
        }

        out.push_str(
            "\nResolve or coordinate with sibling worktrees before pushing \
             (or bypass explicitly with `git push --no-verify`).\n",
        );
        out
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct PushRefUpdate {
    pub(super) local_ref: String,
    pub(super) local_oid: String,
    remote_ref: String,
    pub(super) remote_oid: String,
}

pub(super) fn is_zero_oid(oid: &str) -> bool {
    !oid.is_empty() && oid.chars().all(|c| c == '0')
}

pub(super) fn parse_push_ref_lines(raw: &str) -> Result<Vec<PushRefUpdate>, String> {
    let mut updates = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let (Some(local_ref), Some(local_oid), Some(remote_ref), Some(remote_oid), None) = (
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
            parts.next(),
        ) else {
            return Err(format!("malformed git pre-push ref line: {trimmed:?}"));
        };
        updates.push(PushRefUpdate {
            local_ref: local_ref.to_owned(),
            local_oid: local_oid.to_owned(),
            remote_ref: remote_ref.to_owned(),
            remote_oid: remote_oid.to_owned(),
        });
    }
    Ok(updates)
}

fn run_git_budgeted(
    repo_root: &Path,
    args: &[&str],
    deadline: Instant,
) -> Result<crate::engine::process::BoundedRun, String> {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return Err("pushed-path derivation reached time budget".into());
    }
    git_captured_with_stdin_timeout(repo_root, args, b"", remaining)
        .map_err(|e| format!("git {} failed: {}", args.join(" "), e.into_message()))
}

fn collect_nul_paths(bytes: &[u8], out: &mut HashSet<String>) {
    for raw in bytes.split(|&b| b == 0) {
        if raw.is_empty() {
            continue;
        }
        let text = String::from_utf8_lossy(raw);
        if let Ok(norm) = claims::normalize_rel(&text) {
            out.insert(norm);
        }
    }
}

fn diff_tree_paths(
    repo_root: &Path,
    args: &[&str],
    deadline: Instant,
    out: &mut HashSet<String>,
) -> Result<(), String> {
    let res = run_git_budgeted(repo_root, args, deadline)?;
    if !res.success {
        let stderr = String::from_utf8_lossy(&res.stderr);
        return Err(format!(
            "git {} exited non-zero: {}",
            args.join(" "),
            stderr.trim()
        ));
    }
    collect_nul_paths(&res.stdout, out);
    Ok(())
}

/// Derives the normalized set of repository-relative paths touched by the Git
/// `pre-push` stdin ref lines using strictly local Git commands within
/// `deadline`. Ref deletions (all-zero local OID) contribute zero paths; new
/// branches (all-zero remote OID) diff against the merge-base with the local
/// default base (or `--root` when no distinct base exists). Fails closed on
/// malformed lines, invalid OIDs, git failures, or budget exhaustion.
fn derive_pushed_paths(
    repo_root: &Path,
    ref_lines: &str,
    deadline: Instant,
) -> Result<HashSet<String>, String> {
    let updates = parse_push_ref_lines(ref_lines)?;
    let mut paths = HashSet::new();
    let mut cached_default_base: Option<Option<String>> = None;

    for update in updates {
        if is_zero_oid(&update.local_oid) {
            // Ref deletion: no file content is being pushed.
            continue;
        }
        if update.local_oid == update.remote_oid {
            continue;
        }

        // Verify local_oid resolves to a valid commit in the local object store.
        let verify_arg = format!("{}^{{commit}}", update.local_oid);
        let verified = run_git_budgeted(
            repo_root,
            &["rev-parse", "--verify", "--quiet", &verify_arg],
            deadline,
        )?;
        if !verified.success {
            return Err(format!(
                "pushed local ref {} ({}) does not resolve to a local commit",
                update.local_ref, update.local_oid
            ));
        }

        if !is_zero_oid(&update.remote_oid) {
            let mb = run_git_budgeted(
                repo_root,
                &["merge-base", &update.remote_oid, &update.local_oid],
                deadline,
            )?;
            if mb.success {
                let base_oid = String::from_utf8_lossy(&mb.stdout).trim().to_owned();
                if !base_oid.is_empty() && base_oid != update.local_oid {
                    diff_tree_paths(
                        repo_root,
                        &[
                            "diff-tree",
                            "--no-commit-id",
                            "--name-only",
                            "-r",
                            "-z",
                            &base_oid,
                            &update.local_oid,
                        ],
                        deadline,
                        &mut paths,
                    )?;
                    continue;
                }
                if base_oid == update.local_oid {
                    continue;
                }
            }
        }

        // New-branch push (all-zero remote OID) or remote OID absent locally:
        // diff against merge-base with local default base when distinct.
        let base_oid = cached_default_base
            .get_or_insert_with(|| default_base(repo_root).base.map(|(_, oid)| oid))
            .clone();
        if let Some(base) = base_oid.filter(|b| b != &update.local_oid) {
            let mb = run_git_budgeted(
                repo_root,
                &["merge-base", &base, &update.local_oid],
                deadline,
            )?;
            if mb.success {
                let mb_oid = String::from_utf8_lossy(&mb.stdout).trim().to_owned();
                if !mb_oid.is_empty() && mb_oid != update.local_oid {
                    diff_tree_paths(
                        repo_root,
                        &[
                            "diff-tree",
                            "--no-commit-id",
                            "--name-only",
                            "-r",
                            "-z",
                            &mb_oid,
                            &update.local_oid,
                        ],
                        deadline,
                        &mut paths,
                    )?;
                    continue;
                }
            }
        }

        // Initial push on default branch or unrelated history: inspect commit tree.
        diff_tree_paths(
            repo_root,
            &[
                "diff-tree",
                "--root",
                "--no-commit-id",
                "--name-only",
                "-r",
                "-z",
                &update.local_oid,
            ],
            deadline,
            &mut paths,
        )?;
    }

    Ok(paths)
}

/// Derives the local working-scope path set for standalone `check-collisions`
/// (when neither `--paths` nor Git `pre-push` stdin ref lines were supplied):
/// union of local dirty files (`git status --porcelain=v1 -z`) and `HEAD`-vs-base
/// paths.
fn derive_local_scope_paths(
    repo_root: &Path,
    deadline: Instant,
) -> Result<HashSet<String>, String> {
    let mut paths = HashSet::new();

    // 1. Local dirty/untracked files.
    let status = run_git_budgeted(repo_root, &["status", "--porcelain=v1", "-z"], deadline)?;
    if !status.success {
        let stderr = String::from_utf8_lossy(&status.stderr);
        return Err(format!(
            "git status --porcelain=v1 -z failed: {}",
            stderr.trim()
        ));
    }
    let mut tokens = status.stdout.split(|&b| b == 0).peekable();
    while let Some(entry) = tokens.next() {
        if entry.len() < 4 {
            continue;
        }
        let x = entry[0];
        let y = entry[1];
        let path_str = String::from_utf8_lossy(&entry[3..]);
        if let Ok(norm) = claims::normalize_rel(&path_str) {
            paths.insert(norm);
        }
        if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
            if let Some(orig) = tokens.next() {
                if !orig.is_empty() {
                    let orig_str = String::from_utf8_lossy(orig);
                    if let Ok(norm) = claims::normalize_rel(&orig_str) {
                        paths.insert(norm);
                    }
                }
            }
        }
    }

    // 2. HEAD-vs-base committed paths (skip gracefully on unborn HEAD).
    let head = run_git_budgeted(
        repo_root,
        &["rev-parse", "--verify", "--quiet", "HEAD"],
        deadline,
    )?;
    if !head.success {
        return Ok(paths);
    }
    let head_oid = String::from_utf8_lossy(&head.stdout).trim().to_owned();
    if head_oid.is_empty() {
        return Ok(paths);
    }

    let upstream = run_git_budgeted(
        repo_root,
        &["rev-parse", "--verify", "--quiet", "@{upstream}"],
        deadline,
    )?;
    let base_candidate = if upstream.success {
        let up_oid = String::from_utf8_lossy(&upstream.stdout).trim().to_owned();
        (!up_oid.is_empty()).then_some(up_oid)
    } else {
        default_base(repo_root).base.map(|(_, oid)| oid)
    };

    if let Some(base) = base_candidate.filter(|b| b.as_str() != head_oid.as_str()) {
        let mb = run_git_budgeted(repo_root, &["merge-base", &base, &head_oid], deadline)?;
        if mb.success {
            let mb_oid = String::from_utf8_lossy(&mb.stdout).trim().to_owned();
            if !mb_oid.is_empty() && mb_oid != head_oid {
                diff_tree_paths(
                    repo_root,
                    &[
                        "diff-tree",
                        "--no-commit-id",
                        "--name-only",
                        "-r",
                        "-z",
                        &mb_oid,
                        &head_oid,
                    ],
                    deadline,
                    &mut paths,
                )?;
                return Ok(paths);
            }
            if mb_oid == head_oid {
                return Ok(paths);
            }
        }
    }

    // HEAD is the default branch itself (no distinct upstream/base): scope to
    // the paths modified in HEAD (or root commit tree).
    diff_tree_paths(
        repo_root,
        &[
            "diff-tree",
            "--root",
            "--no-commit-id",
            "--name-only",
            "-r",
            "-z",
            &head_oid,
        ],
        deadline,
        &mut paths,
    )?;

    Ok(paths)
}

/// Runs all local collision checks for `repo_root`:
/// 1. Uncommitted edits overlapping sibling worktrees.
/// 2. Active cross-worktree declared file and symbol claims (`file-claims.jsonl` + `lanes/claims.json`).
/// 3. Committed-but-unmerged branch divergence against sibling worktrees using `ObjectQuarantine`.
pub fn check_collisions(
    repo_root: &Path,
    paths_filter: Option<&[String]>,
    budget: Duration,
) -> CollisionCheckReport {
    check_collisions_for_push(repo_root, paths_filter, None, budget)
}

/// Runs all local collision checks for `repo_root`, optionally scoping Step 2
/// declared-claim checks to the pushed path set derived from Git `pre-push`
/// stdin `ref_lines` (falling back to local dirty files plus `HEAD`-vs-base
/// paths when neither `paths_filter` nor `ref_lines` is supplied).
pub fn check_collisions_for_push(
    repo_root: &Path,
    paths_filter: Option<&[String]>,
    ref_lines: Option<&str>,
    budget: Duration,
) -> CollisionCheckReport {
    let started = Instant::now();
    let deadline = started.checked_add(budget).unwrap_or(started);
    let repo_str = repo_root.to_string_lossy().into_owned();

    let mut report = CollisionCheckReport {
        ok: true,
        clean: false,
        repo_root: repo_str.clone(),
        ..CollisionCheckReport::default()
    };

    let explicit_filter: Option<HashSet<String>> = paths_filter.and_then(|paths| {
        let normalized: HashSet<String> = paths
            .iter()
            .filter_map(|p| claims::normalize_rel(p).ok())
            .collect();
        (!normalized.is_empty()).then_some(normalized)
    });

    // 1. Uncommitted edits across sibling worktrees.
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        report
            .incomplete_reasons
            .push("uncommitted collision scan reached time budget before starting".into());
    } else {
        let risk = insights::collision_risk(&repo_str);
        if risk.scanned_worktrees == 0 {
            report.incomplete_reasons.push(format!(
                "uncommitted collision scan could not run: {}",
                if risk.error.is_empty() {
                    "no worktrees scanned"
                } else {
                    &risk.error
                }
            ));
        } else {
            if risk.failed_worktrees > 0 {
                report.incomplete_reasons.push(format!(
                    "{} worktree(s) could not be read during uncommitted scan ({})",
                    risk.failed_worktrees, risk.error
                ));
            }
            if risk.unscanned_worktrees > 0 {
                report.incomplete_reasons.push(format!(
                    "{} worktree(s) were not scanned within budget",
                    risk.unscanned_worktrees
                ));
            }
            if risk.truncated {
                report
                    .incomplete_reasons
                    .push("uncommitted collision list was truncated".into());
            }
            for item in &risk.items {
                if explicit_filter
                    .as_ref()
                    .is_some_and(|filter| !filter.contains(&item.path))
                {
                    continue;
                }
                let touches_here = item
                    .worktrees
                    .iter()
                    .any(|party| same_path(&party.path, repo_root));
                let sibling_paths: Vec<String> = item
                    .worktrees
                    .iter()
                    .filter(|party| !same_path(&party.path, repo_root))
                    .map(|party| party.path.clone())
                    .collect();
                if touches_here && !sibling_paths.is_empty() {
                    report.uncommitted_conflicts.push(UncommittedConflictItem {
                        path: item.path.clone(),
                        worktrees: sibling_paths,
                    });
                }
            }
        }
    }

    // 2. Active cross-worktree declared file & symbol claims, scoped to the
    //    explicit `--paths` filter, pushed ref paths (for `pre-push`), or local
    //    dirty + HEAD-vs-base paths (for standalone `check-collisions`).
    let claim_scope: Option<HashSet<String>> = if let Some(ref explicit) = explicit_filter {
        Some(explicit.clone())
    } else if let Some(raw_refs) = ref_lines.filter(|s| !s.trim().is_empty()) {
        match derive_pushed_paths(repo_root, raw_refs, deadline) {
            Ok(paths) => Some(paths),
            Err(err) => {
                report
                    .incomplete_reasons
                    .push(format!("pushed-path derivation failed ({err})"));
                None
            }
        }
    } else {
        match derive_local_scope_paths(repo_root, deadline) {
            Ok(paths) => Some(paths),
            Err(err) => {
                report
                    .incomplete_reasons
                    .push(format!("local path scope derivation failed ({err})"));
                None
            }
        }
    };

    if let Some(ref scope) = claim_scope {
        match claims::read_unified(repo_root, claims::now_ms()) {
            Ok(read) => {
                if !read.untrusted {
                    if let Some(degraded) = read.degraded() {
                        report
                            .incomplete_reasons
                            .push(format!("claim store was degraded ({degraded})"));
                    }
                    let mut seen = HashSet::new();
                    for claim in read.rows.iter().rev() {
                        if claim.source != ClaimSource::Declared {
                            continue;
                        }
                        if same_path(&claim.worktree, repo_root) {
                            continue;
                        }
                        if !scope.contains(&claim.path) {
                            continue;
                        }
                        let run_id = claim.run_id.clone().unwrap_or_default();
                        if run_id.is_empty() {
                            continue;
                        }
                        if seen.insert((claim.path.clone(), run_id.clone())) {
                            report.declared_claim_conflicts.push(DeclaredClaimItem {
                                path: claim.path.clone(),
                                run_id,
                                worktree: claim.worktree.clone(),
                                session_id: claim.session_id.clone(),
                                claimed_symbols: claim.claimed_symbols.clone(),
                            });
                        }
                    }
                }
            }
            Err(err) => {
                report
                    .incomplete_reasons
                    .push(format!("claim store could not be read ({err})"));
            }
        }
    }

    // 3. Committed-but-unmerged branch divergence against sibling worktrees.
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        report
            .incomplete_reasons
            .push("committed divergence scan reached time budget before starting".into());
    } else {
        let committed = merge_conflicts::committed_divergence_for_repo(
            &repo_str,
            repo_root,
            explicit_filter.as_ref(),
            remaining,
        );
        if !committed.ok && !committed.incomplete_reason.is_empty() {
            report.incomplete_reasons.push(committed.incomplete_reason);
        }
        report.committed_divergences = committed.diverged;
    }

    report.ok = report.incomplete_reasons.is_empty();
    report.clean = report.ok
        && report.uncommitted_conflicts.is_empty()
        && report.declared_claim_conflicts.is_empty()
        && report.committed_divergences.is_empty();
    report
}

/// Held while hook files are written: two writers would replace and sweep the
/// same files.
static WRITING_HOOKS: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn writing_hooks() -> std::sync::MutexGuard<'static, ()> {
    WRITING_HOOKS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

const PASSTHROUGH_MARKER: &str = "# waylode-collision-guard passthrough";
const SHIM_METADATA_FILE: &str = ".waylode-hooks-meta.json";
const SHIM_BASE: &str = "waylode-hooks";

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
struct HooksShimMetadata {
    version: u32,
    previous_local_hooks_path: Option<String>,
    original_hooks_dir: Option<String>,
    /// Whether the hook files also run the secret scan.
    #[serde(default)]
    secret_scan: bool,
    /// The program the hook files run, kept for a rewrite that has none: an
    /// agent launch must not take it out of them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    hook_binary: Option<String>,
}

impl HooksShimMetadata {
    fn name_hook_binary(&mut self, path: Option<PathBuf>) {
        if let Some(path) = path.filter(|path| path.is_absolute()) {
            self.hook_binary = Some(path.to_string_lossy().into_owned());
        }
    }
}

/// The program the `pre-push` file in `dir` runs, for an installation whose
/// record does not say.
fn named_in_files(dir: &Path) -> Option<PathBuf> {
    let text = std::fs::read_to_string(dir.join("pre-push")).ok()?;
    text.lines().find_map(|line| {
        let line = line.trim_start();
        let word = line.strip_prefix("waylode_hook=").or_else(|| {
            line.strip_prefix("if [ -x ")
                .and_then(|rest| rest.strip_suffix(" ]; then"))
        })?;
        let quoted = word.strip_prefix('\'')?.strip_suffix('\'')?;
        let path = PathBuf::from(quoted.replace(r"'\''", "'"));
        path.is_absolute().then_some(path)
    })
}

/// Whether `path` is in a folder a build writes to, and so belongs to no
/// installed app: `target` by name, or a folder cargo marked as its own.
fn in_build_folder(path: &Path) -> bool {
    path.ancestors().skip(1).any(|dir| {
        dir.file_name()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|name| name == "target" || name.starts_with("target-"))
            || dir.join("CACHEDIR.TAG").is_file()
    })
}

/// Which program hook files are to run when nobody asked for one by installing.
#[derive(Debug, PartialEq, Eq)]
enum Naming {
    Name(PathBuf),
    /// There is none to name: the recorded one is not the hook any more, or there
    /// was none, and none was offered.
    NoProgram,
    /// The recorded one is healthy but its scans do not answer the hook files,
    /// and the offered one is a build's.
    TooOld(PathBuf),
    /// The recorded one could not be asked this time.
    NoAnswer,
}

/// The recorded program stays as long as it runs and identifies itself. The
/// `offered` one, the running app's, takes its place only when it does not, or
/// when `scans` needs an answer it cannot give and the offered one is installed.
/// Otherwise a development build would take over an installation's hook files.
fn program_to_name(recorded: Option<&Path>, offered: Option<&Path>, scans: bool) -> Naming {
    let offered = offered.filter(|path| path.is_absolute());
    let take = || offered.map_or(Naming::NoProgram, |path| Naming::Name(path.to_path_buf()));
    let Some(recorded) = recorded else {
        return take();
    };
    let keep = || Naming::Name(recorded.to_path_buf());
    if offered == Some(recorded) {
        return keep();
    }
    match claude_hook::ask(recorded) {
        Asked::Hook { answers_scan } if answers_scan || !scans => keep(),
        Asked::Hook { .. } => match offered {
            Some(path) if !in_build_folder(path) => Naming::Name(path.to_path_buf()),
            _ => Naming::TooOld(recorded.to_path_buf()),
        },
        Asked::NotTheHook(_) => take(),
        Asked::NoAnswer(_) => Naming::NoAnswer,
    }
}

/// The repository's own `core.hooksPath`, or `None` when it sets none. A read
/// that failed is an error: taken for "none", it would lose the person's folder.
fn local_hooks_path(repo_root: &Path) -> Result<Option<String>, String> {
    let out = git_captured_with_stdin_timeout(
        repo_root,
        &["config", "--local", "--get", "core.hooksPath"],
        b"",
        Duration::from_secs(2),
    )
    .map_err(|e| format!("could not read core.hooksPath: {}", e.into_message()))?;
    match (out.success, out.status_code) {
        (true, _) => {
            let val = String::from_utf8_lossy(&out.stdout).trim().to_owned();
            Ok((!val.is_empty()).then_some(val))
        }
        // Git's answer for a key that is not set.
        (false, 1) => Ok(None),
        (false, code) => Err(format!(
            "could not read core.hooksPath: git exited with {code}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// Whether this checkout's hooks folder comes from its own `config.worktree`
/// (`extensions.worktreeConfig`), which no other checkout reads.
fn hooks_path_is_this_worktrees_own(repo_root: &Path) -> Result<bool, String> {
    let out = git_captured_with_stdin_timeout(
        repo_root,
        &["config", "--show-scope", "--get", "core.hooksPath"],
        b"",
        Duration::from_secs(2),
    )
    .map_err(|e| format!("could not read core.hooksPath: {}", e.into_message()))?;
    match (out.success, out.status_code) {
        (true, _) => Ok(out.stdout.starts_with(b"worktree\t")),
        (false, 1) => Ok(false),
        (false, code) => Err(format!(
            "could not read core.hooksPath: git exited with {code}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )),
    }
}

/// Why nothing is written from a checkout that runs other hooks than the rest of
/// the repository: the shim folder and its record are one for all checkouts.
fn differs_from_shared(repo_root: &Path, effective: &Path) -> String {
    format!(
        "{} runs its Git hooks from {}, not from the folder the repository's shared config names. Waylode's hook folder serves every checkout of a repository, so nothing was changed. Run `waylode-hook install-pre-push` in a checkout without its own core.hooksPath",
        repo_root.display(),
        effective.display()
    )
}

/// The copy of a shim folder's record that is kept beside the folder, so losing
/// the folder does not lose what the person had before.
fn record_beside(shim_dir: &Path) -> PathBuf {
    let mut name = shim_dir.as_os_str().to_os_string();
    name.push(".json");
    PathBuf::from(name)
}

/// Why a hook folder was not put right.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum HooksProblem {
    /// Nothing says which hooks the person had. Only they can end that.
    OriginalUnknown(String),
    /// Hooks stay missing or out of date until the person acts.
    ActNeeded(String),
    /// It did not work this time: a timeout, a locked file. Tried again when the
    /// repository is opened next.
    NotNow(String),
}

impl From<String> for HooksProblem {
    fn from(message: String) -> Self {
        Self::NotNow(message)
    }
}

impl From<HooksProblem> for String {
    fn from(problem: HooksProblem) -> Self {
        match problem {
            HooksProblem::OriginalUnknown(message)
            | HooksProblem::ActNeeded(message)
            | HooksProblem::NotNow(message) => message,
        }
    }
}

/// Reads one record. Only a regular file of this user's counts: it names a
/// folder whose hooks will run. A file that is there and cannot be read is an
/// error, not a missing record.
fn read_record(path: &Path) -> Result<Option<HooksShimMetadata>, String> {
    let failed = |e: std::io::Error| match e.kind() {
        std::io::ErrorKind::NotFound => Ok(None),
        _ => Err(format!("could not read {}: {e}", path.display())),
    };
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) => return failed(e),
    };
    if !meta.is_file() {
        return Ok(None);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        // SAFETY: `geteuid` takes nothing and cannot fail.
        if meta.uid() != unsafe { libc::geteuid() } {
            return Ok(None);
        }
    }
    match std::fs::read(path) {
        Ok(raw) => Ok(serde_json::from_slice(&raw).ok()),
        Err(e) => failed(e),
    }
}

/// The first record the folders in `shim_dirs` have, inside or beside them.
fn find_record(shim_dirs: &[&Path]) -> Result<Option<HooksShimMetadata>, String> {
    let mut unread = None;
    for dir in shim_dirs {
        for path in [dir.join(SHIM_METADATA_FILE), record_beside(dir)] {
            match read_record(&path) {
                Ok(Some(record)) => return Ok(Some(record)),
                Ok(None) => {}
                Err(error) => unread = Some(error),
            }
        }
    }
    unread.map_or(Ok(None), Err)
}

/// Writes one record in one step, so a crash or a full disk leaves the old one.
/// One that already says this is left alone.
fn write_record(path: &Path, record: &HooksShimMetadata) -> Result<(), String> {
    if read_record(path).is_ok_and(|there| there.as_ref() == Some(record)) {
        return Ok(());
    }
    let serialized = serde_json::to_string_pretty(record)
        .map_err(|e| format!("could not serialize hooks shim metadata: {e}"))?;
    crate::engine::agent_bus::write_durable_atomic_0600(path, format!("{serialized}\n").as_bytes())
        .map_err(|e| format!("could not write hooks shim metadata: {e}"))
}

fn write_shim_metadata(shim_dir: &Path, meta: &HooksShimMetadata) -> Result<(), String> {
    write_record(&record_beside(shim_dir), meta)?;
    write_record(&shim_dir.join(SHIM_METADATA_FILE), meta)
}

fn encode_original_hooks_dir(repo_root: &Path, orig_dir: &Path) -> String {
    if let Some(rel) = repo_relative_hooks_dir(repo_root, orig_dir) {
        rel.to_string_lossy().replace('\\', "/")
    } else {
        orig_dir.to_string_lossy().into_owned()
    }
}

fn decode_original_hooks_dir(repo_root: &Path, recorded: &str) -> PathBuf {
    let path = PathBuf::from(recorded);
    if path.is_absolute() {
        path
    } else {
        repo_root.join(path)
    }
}

/// The folder every repository's shim folder is in, under the state folder: git
/// keeps running what `core.hooksPath` names long after this process ended, and
/// the runtime folder is emptied when the person logs out of Linux.
fn hooks_base_dir() -> Result<PathBuf, String> {
    crate::path_layout::state_dir()
        .map(|state| state.join(SHIM_BASE))
        .ok_or_else(|| {
            "Waylode has no state folder to keep the hook files in; set HOME or WAYLODE_STATE_DIR"
                .to_string()
        })
}

/// Whether `candidate` is a shim folder Waylode made for this repository,
/// wherever it is: an earlier build used the runtime folder, whose path depends
/// on the session, so it is known by its last two names.
fn is_shim_dir_of(candidate: &Path, repo_hash: &str) -> bool {
    candidate.file_name() == Some(std::ffi::OsStr::new(repo_hash))
        && candidate.parent().and_then(Path::file_name) == Some(std::ffi::OsStr::new(SHIM_BASE))
}

/// What to tell the person when git is pointed at a Waylode folder and nothing
/// says which hooks they had before.
fn lost_record(shim_dir: &Path) -> String {
    format!(
        "core.hooksPath names {}, a Waylode folder, and there is no record of the hooks folder you had before, so none of your own Git hooks can run in this repository. Name it with `git config --local core.hooksPath <folder>`, or run `git config --local --unset core.hooksPath` if you had none. Then `waylode-hook install-pre-push` turns the collision check back on",
        shim_dir.display()
    )
}

fn common_dir_hash(common_dir: &Path) -> String {
    let canonical = std::fs::canonicalize(common_dir).unwrap_or_else(|_| common_dir.to_path_buf());
    let mut hasher = Sha256::new();
    hasher.update(canonical.to_string_lossy().as_bytes());
    let digest = hasher.finalize();
    waylode_protocol::canonical::hex_encode(&digest)[..16].to_string()
}

/// Returns the legacy `<git-common-dir>/waylode-hooks` directory used before
/// collision-gate shims moved into Waylode's own storage.
pub(crate) fn legacy_shim_hooks_dir(repo_root: &Path) -> Result<PathBuf, String> {
    let common = resolve_git_common_dir(repo_root).map_err(|e| e.into_message())?;
    Ok(common.join(SHIM_BASE))
}

/// Returns the repository-hashed Waylode shim hooks directory under
/// `path_layout::state_dir()` used for `core.hooksPath` hook chaining without
/// creating files inside `<git-common-dir>`.
pub fn shim_hooks_dir(repo_root: &Path) -> Result<PathBuf, String> {
    let common = resolve_git_common_dir(repo_root).map_err(|e| e.into_message())?;
    Ok(hooks_base_dir()?.join(common_dir_hash(&common)))
}

/// Makes the folder `path` is in, for this user only. One that is there and is
/// not Waylode's keeps its permissions: the oldest installations sit right in
/// `<git-common-dir>`, which a shared repository opens to other users.
fn ensure_owner_only_parent(path: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        if let Some(parent) = path.parent() {
            let mut parent_builder = std::fs::DirBuilder::new();
            parent_builder.recursive(true).mode(0o700);
            parent_builder.create(parent).map_err(|e| {
                format!(
                    "could not create waylode hooks directory {}: {e}",
                    parent.display()
                )
            })?;
            let parent_meta = std::fs::symlink_metadata(parent)
                .map_err(|e| format!("could not stat {}: {e}", parent.display()))?;
            if parent_meta.file_type().is_symlink() || !parent_meta.is_dir() {
                return Err(format!(
                    "refusing to use non-directory or symlink hooks parent {}",
                    parent.display()
                ));
            }
            if parent.file_name() == Some(std::ffi::OsStr::new(SHIM_BASE)) {
                std::fs::set_permissions(parent, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("could not chmod {}: {e}", parent.display()))?;
            }
        }
    }
    #[cfg(not(unix))]
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| {
            format!(
                "could not create waylode hooks directory {}: {e}",
                parent.display()
            )
        })?;
    }
    Ok(())
}

fn ensure_owner_only_dir(dir: &Path) -> Result<(), String> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{DirBuilderExt as _, PermissionsExt as _};
        ensure_owner_only_parent(dir)?;
        let mut builder = std::fs::DirBuilder::new();
        builder.recursive(true).mode(0o700);
        builder.create(dir).map_err(|e| {
            format!(
                "could not create waylode hooks shim directory {}: {e}",
                dir.display()
            )
        })?;
        let meta = std::fs::symlink_metadata(dir)
            .map_err(|e| format!("could not stat {}: {e}", dir.display()))?;
        if meta.file_type().is_symlink() || !meta.is_dir() {
            return Err(format!(
                "refusing to use non-directory or symlink hooks shim directory {}",
                dir.display()
            ));
        }
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("could not chmod {}: {e}", dir.display()))?;
    }
    #[cfg(not(unix))]
    {
        std::fs::create_dir_all(dir).map_err(|e| {
            format!(
                "could not create waylode hooks shim directory {}: {e}",
                dir.display()
            )
        })?;
    }
    Ok(())
}

/// Resolves the directory where Git executes repository hooks for `repo_root`
/// via `git rev-parse --git-path hooks` (honoring local, global, and worktree
/// `core.hooksPath` configuration, else `<git-common-dir>/hooks`).
pub fn resolve_hooks_dir(repo_root: &Path) -> Result<PathBuf, String> {
    if let Ok(out) = git_captured_with_stdin_timeout(
        repo_root,
        &["rev-parse", "--git-path", "hooks"],
        b"",
        Duration::from_secs(2),
    ) {
        if out.success {
            let stdout = String::from_utf8_lossy(&out.stdout);
            let configured = stdout.trim();
            if !configured.is_empty() {
                let path = PathBuf::from(configured);
                return Ok(if path.is_absolute() {
                    path
                } else {
                    repo_root.join(path)
                });
            }
        }
    }
    let common = resolve_git_common_dir(repo_root).map_err(|e| e.into_message())?;
    Ok(common.join("hooks"))
}

fn posix_single_quote(raw: &str) -> String {
    format!("'{}'", raw.replace('\'', r"'\''"))
}

#[cfg(unix)]
fn is_runnable_hook(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(path)
        .is_ok_and(|meta| meta.is_file() && meta.permissions().mode() & 0o111 != 0)
}

#[cfg(not(unix))]
fn is_runnable_hook(path: &Path) -> bool {
    path.is_file()
}

/// Computes a repo-relative hooks directory path when `hooks_dir` lives inside
/// the tracked working tree (e.g. `.githooks`), excluding `.git*` directories
/// so linked worktrees resolve `.githooks` against their own top-level while
/// `<git-common-dir>/hooks` stays absolute.
fn repo_relative_hooks_dir(repo_root: &Path, hooks_dir: &Path) -> Option<PathBuf> {
    let rel = hooks_dir
        .strip_prefix(repo_root)
        .ok()
        .map(Path::to_path_buf)
        .or_else(|| {
            let canon_root = std::fs::canonicalize(repo_root).ok()?;
            let canon_hooks = std::fs::canonicalize(hooks_dir).ok()?;
            canon_hooks
                .strip_prefix(&canon_root)
                .ok()
                .map(Path::to_path_buf)
        })?;
    let first = rel.components().next()?;
    let first_str = first.as_os_str().to_string_lossy();
    if first_str.is_empty() || first_str == ".git" || first_str == "." {
        return None;
    }
    Some(rel)
}

fn hook_target_assignment(repo_root: &Path, hooks_dir: &Path, hook_name: &str) -> String {
    if let Some(rel_dir) = repo_relative_hooks_dir(repo_root, hooks_dir) {
        let rel_hook = rel_dir.join(hook_name);
        let rel_str = rel_hook.to_string_lossy().replace('\\', "/");
        format!("orig_hook=\"$repo_root/\"{}", posix_single_quote(&rel_str))
    } else {
        let abs_hook = hooks_dir.join(hook_name);
        format!(
            "orig_hook={}",
            posix_single_quote(&abs_hook.to_string_lossy())
        )
    }
}

/// The word a hook file sets `waylode_hook` to. A path that is not absolute is
/// left out: git runs hooks at the top of the checkout, where it would name a
/// file of the repository.
fn hook_word(hook_binary: Option<&Path>) -> String {
    let binary = hook_binary
        .filter(|path| path.is_absolute())
        .map(|path| path.to_string_lossy().into_owned())
        .unwrap_or_default();
    posix_single_quote(&binary)
}

/// The lines that run the collision check before a push. Only the program named
/// here runs, never one found on `PATH`. A conflict (1) or an incomplete check
/// (2) stops the push; a check that cannot run says so and lets it go on.
const COLLISION_CHECK_BLOCK: &str = r#"waylode_hook=@HOOK@
waylode_why=
if [ -z "$waylode_hook" ]; then
  waylode_why='these hook files name no waylode-hook program'
elif [ ! -f "$waylode_hook" ] || [ ! -x "$waylode_hook" ]; then
  waylode_why="no program that can run is at $waylode_hook"
elif "$waylode_hook" pre-push --repo "$repo_root" "$@" < <(printf '%s' "$waylode_ref_lines"); then
  :
else
  waylode_status=$?
  case "$waylode_status" in
    1 | 2) exit "$waylode_status" ;;
    *) waylode_why="$waylode_hook exited with status $waylode_status" ;;
  esac
fi
if [ -n "$waylode_why" ]; then
  printf '%s\n' "waylode: the collision check did not run ($waylode_why); the push goes on. To repair it, run waylode-hook install-pre-push in this repository." >&2
fi
"#;

fn managed_pre_push_block(hook_binary: Option<&Path>) -> String {
    let invocation = COLLISION_CHECK_BLOCK.replace("@HOOK@", &hook_word(hook_binary));
    format!("{HOOK_MARKER_START}\n{invocation}{HOOK_MARKER_END}\n")
}

/// The lines that run the secret scan, in POSIX sh. Only the program named here
/// runs, never one found on `PATH`, and git goes on only when that program says
/// the scan passed.
const SECRET_SCAN_BLOCK: &str = r#"if [ "${WAYLODE_SKIP_SECRET_SCAN:-0}" != 1 ]; then
  waylode_hook=@HOOK@
  waylode_why=
  if [ -z "$waylode_hook" ]; then
    waylode_why='These hook files name no waylode-hook program.'
  elif [ ! -f "$waylode_hook" ] || [ ! -x "$waylode_hook" ]; then
    waylode_why="No program that can run is at $waylode_hook."
  else
    if waylode_said="$(WAYLODE_SCAN_ANSWER=1 "$waylode_hook" @MODE@ --repo "$repo_root" "$@"@STDIN@)"; then
      waylode_status=0
    else
      waylode_status=$?
    fi
    case "$waylode_status:$waylode_said" in
      '0:@PASSED@') ;;
      0:*) waylode_why="$waylode_hook did not say that the scan passed: it is older than these hook files, or it is not waylode-hook." ;;
      *':@REFUSED@') exit "$waylode_status" ;;
      *) waylode_why="$waylode_hook did not finish the scan: it exited with status $waylode_status." ;;
    esac
  fi
  if [ -n "$waylode_why" ]; then
    printf '%s\n' \
      "Stopped: the secret scan did not run. $waylode_why" \
      'To repair: reinstall or update Waylode, then run `waylode-hook install-pre-push --secret-scan` in this repository, by its full path if it is not on your PATH.' \
      'To remove these hooks: run `waylode-hook uninstall-pre-push`, or `git config --local --unset core.hooksPath` if this repository had no core.hooksPath of its own.' \
      'To run one git command without the scan, set WAYLODE_SKIP_SECRET_SCAN=1 for it.' >&2
    exit 1
  fi
fi
"#;

/// [`SECRET_SCAN_BLOCK`] for `mode`, with `stdin` redirected into the scan.
/// Unlike the collision check, a scan that cannot run stops the git command:
/// the person asked for it, and git would go on as if it had passed.
fn secret_scan_block(hook_binary: Option<&Path>, mode: &str, stdin: &str) -> String {
    // The path last, so nothing in it is taken for a placeholder.
    SECRET_SCAN_BLOCK
        .replace("@MODE@", mode)
        .replace("@PASSED@", &git_hooks::passed_line(mode))
        .replace("@REFUSED@", &git_hooks::refused_line(mode))
        .replace("@STDIN@", stdin)
        .replace("@HOOK@", &hook_word(hook_binary))
}

/// Whether the hook files in `dir`, which `record` stands for, are to be written
/// again: the program they run (`recorded`) is not the hook any more, or they do
/// not run it the way [`COLLISION_CHECK_BLOCK`] and [`SECRET_SCAN_BLOCK`] do.
fn hook_files_are_stale(
    dir: &Path,
    record: &HooksShimMetadata,
    recorded: Option<&Path>,
    offered: Option<&Path>,
) -> bool {
    let file = |name: &str| std::fs::read_to_string(dir.join(name));
    let old_form = if record.secret_scan {
        let names_it = format!("waylode_hook={}\n", hook_word(recorded));
        recorded.is_none()
            || git_hooks::COMMIT_HOOKS
                .into_iter()
                .chain([("pre-push", git_hooks::PRE_PUSH)])
                .any(|(name, mode)| {
                    !file(name).is_ok_and(|text| {
                        text.contains(&git_hooks::passed_line(mode)) && text.contains(&names_it)
                    })
                })
    } else {
        file("pre-push").is_ok_and(|text| {
            text.contains("command -v waylode-hook") || text.contains("waylode_hook=''\n")
        })
    };
    old_form
        || recorded.is_some_and(|path| {
            offered != Some(path) && matches!(claude_hook::ask(path), Asked::NotTheHook(_))
        })
}

fn build_pre_push_shim(
    repo_root: &Path,
    hook_binary: Option<&Path>,
    original_hooks_dir: &Path,
    secret_scan: bool,
) -> String {
    let mut block = managed_pre_push_block(hook_binary);
    if secret_scan {
        block.push_str(&secret_scan_block(
            hook_binary,
            git_hooks::PRE_PUSH,
            " < <(printf '%s' \"$waylode_ref_lines\")",
        ));
    }
    let mut script = format!(
        "#!/usr/bin/env bash\nset -euo pipefail\n\nrepo_root=\"$(git rev-parse --show-toplevel)\"\nwaylode_ref_lines=\"$(cat; printf x)\"\nwaylode_ref_lines=\"${{waylode_ref_lines%x}}\"\n{block}"
    );
    let assign = hook_target_assignment(repo_root, original_hooks_dir, "pre-push");
    script.push_str(&format!(
        "\n{assign}\nif [ -x \"$orig_hook\" ]; then\n  exec \"$orig_hook\" \"$@\" < <(printf '%s' \"$waylode_ref_lines\")\nfi\n"
    ));
    script
}

/// A hook file that runs `before`, then the person's own `hook_name`, if any.
fn build_passthrough_shim(
    repo_root: &Path,
    original_hooks_dir: &Path,
    hook_name: &str,
    before: &str,
) -> String {
    let assign = hook_target_assignment(repo_root, original_hooks_dir, hook_name);
    format!(
        "#!/usr/bin/env bash\n{PASSTHROUGH_MARKER}\nset -euo pipefail\nrepo_root=\"$(git rev-parse --show-toplevel)\"\n{before}{assign}\nif [ -x \"$orig_hook\" ]; then\n  exec \"$orig_hook\" \"$@\"\nfi\n"
    )
}

/// Puts `content` at `path` in one step, already executable: git may run the
/// file while it is replaced, and half a hook, or one it cannot execute, lets the
/// commit through.
fn write_executable_script(path: &Path, content: &str) -> Result<(), String> {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let new = path.with_file_name(format!(
        ".{name}.{}-{}.new",
        std::process::id(),
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    ));
    let written = std::fs::write(&new, content)
        .map_err(|e| format!("could not write {}: {e}", path.display()))
        .and_then(|()| {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                std::fs::set_permissions(&new, std::fs::Permissions::from_mode(0o700))
                    .map_err(|e| format!("could not chmod {}: {e}", path.display()))?;
            }
            std::fs::rename(&new, path)
                .map_err(|e| format!("could not write {}: {e}", path.display()))
        });
    if written.is_err() {
        let _ = std::fs::remove_file(&new);
    }
    written
}

/// Materializes a Waylode shim hooks directory under `path_layout::state_dir()`
/// (leaving `<git-common-dir>` untouched) without modifying tracked repository
/// hook files. Generates a `pre-push` shim that runs `waylode-hook pre-push`
/// first (aborting on non-zero exit) and chains to the resolved original
/// `pre-push` hook with stdin and arguments preserved, plus pass-through shims
/// for all other runnable hooks in the resolved original hooks directory.
///
/// Requires a [`TrustedRepoRoot`] proof token so untrusted repositories can
/// never trigger shim materialization.
///
/// Refuses when git already runs a Waylode shim folder and no record says which
/// hooks the person had: a shim without them would silently drop them. Refuses
/// too in a checkout whose own config names another hooks folder than the shared
/// one: the shim folder serves every checkout.
///
/// Returns the shim hooks directory path.
pub fn materialize_hooks_shim_dir(
    trusted_repo: &TrustedRepoRoot,
    hook_binary: Option<&Path>,
) -> Result<PathBuf, String> {
    materialize_shims(trusted_repo, hook_binary, false, false)
}

/// [`materialize_hooks_shim_dir`], with the secret scan when `secret_scan` or
/// when the installation git runs now already has it.
fn materialize_shims(
    trusted_repo: &TrustedRepoRoot,
    hook_binary: Option<&Path>,
    secret_scan: bool,
    installs: bool,
) -> Result<PathBuf, String> {
    let _writing = writing_hooks();
    let repo_root = trusted_repo.path();
    let shim_dir = shim_hooks_dir(repo_root)?;
    let legacy_dir = legacy_shim_hooks_dir(repo_root)?;
    let resolved_original = resolve_hooks_dir(repo_root)?;
    let is_shim = |candidate: &Path| is_any_shim_dir(candidate, &shim_dir, &legacy_dir);
    let shared = local_hooks_path(repo_root)?;
    let shared_shim = shared
        .as_deref()
        .map(|raw| decode_original_hooks_dir(repo_root, raw))
        .filter(|dir| is_shim(dir));
    let differs = match &shared_shim {
        Some(active) => !same_path(&resolved_original, active),
        None => hooks_path_is_this_worktrees_own(repo_root)?,
    };
    if differs {
        return Err(differs_from_shared(repo_root, &resolved_original));
    }

    let mut record = if is_shim(&resolved_original) {
        // What was recorded stays as it was written, whichever checkout asks.
        recorded_original(repo_root, &resolved_original, &shim_dir, &legacy_dir)?
    } else {
        // Git runs the person's own folder now, so what it says now is what an
        // uninstall restores, not what an earlier record said.
        HooksShimMetadata {
            version: 1,
            previous_local_hooks_path: shared,
            original_hooks_dir: Some(encode_original_hooks_dir(repo_root, &resolved_original)),
            secret_scan: false,
            hook_binary: None,
        }
    };
    record.secret_scan |= secret_scan;
    // What the files here run already, whether or not git is pointed at them.
    let recorded = record
        .hook_binary
        .clone()
        .or_else(|| find_record(&[&shim_dir]).ok()??.hook_binary)
        .map(PathBuf::from)
        .or_else(|| named_in_files(&shim_dir))
        .or_else(|| named_in_files(&resolved_original).filter(|_| is_shim(&resolved_original)));
    let offered = hook_binary.filter(|path| path.is_absolute());
    let named = if installs || offered.is_none() {
        offered.map(Path::to_path_buf).or(recorded)
    } else {
        match program_to_name(recorded.as_deref(), offered, record.secret_scan) {
            Naming::Name(path) => Some(path),
            Naming::NoProgram => recorded,
            // The files stay as they are; opening the repository says why.
            Naming::TooOld(_) | Naming::NoAnswer
                if is_runnable_hook(&shim_dir.join("pre-push")) =>
            {
                return Ok(shim_dir);
            }
            Naming::TooOld(_) | Naming::NoAnswer => recorded,
        }
    };
    record.name_hook_binary(named);
    ensure_owner_only_dir(&shim_dir)?;
    write_shim_metadata(&shim_dir, &record)?;
    write_shim_scripts(&shim_dir, repo_root, &record)?;
    Ok(shim_dir)
}

/// The record of what the shim folder `active` replaced: its own, else the one
/// kept in the state folder.
fn recorded_original(
    repo_root: &Path,
    active: &Path,
    shim_dir: &Path,
    legacy_dir: &Path,
) -> Result<HooksShimMetadata, HooksProblem> {
    find_record(&[active, shim_dir, legacy_dir])?
        .filter(|record| {
            record.original_hooks_dir.as_deref().is_some_and(|raw| {
                let original = decode_original_hooks_dir(repo_root, raw);
                !is_any_shim_dir(&original, shim_dir, legacy_dir)
            })
        })
        .ok_or_else(|| HooksProblem::OriginalUnknown(lost_record(active)))
}

/// The repository's main checkout, or `None` when it has none (a bare repository
/// with worktrees).
fn main_checkout(repo_root: &Path) -> Result<Option<PathBuf>, String> {
    let directories = |checkout: &Path| {
        crate::repository_trust::git_directories(checkout).map_err(|e| e.into_message())
    };
    let (own, common) = directories(repo_root)?;
    if same_path(&own, &common) {
        return Ok(Some(repo_root.to_path_buf()));
    }
    let main =
        crate::engine::worktree::resolve_main_checkout(repo_root).map_err(|e| e.into_message())?;
    let (main_own, _) = directories(&main)?;
    Ok(same_path(&main_own, &common).then_some(main))
}

/// Writes the hook files `record` stands for into `target`.
///
/// The folder serves every checkout, and a tracked hooks folder has what each
/// checkout's branch has: a hook that the main checkout or this one has is passed
/// on. The script itself runs the file of the checkout it is started in, if any.
fn write_shim_scripts(
    target: &Path,
    repo_root: &Path,
    record: &HooksShimMetadata,
) -> Result<(), String> {
    let raw = record
        .original_hooks_dir
        .as_deref()
        .ok_or_else(|| lost_record(target))?;
    let original_hooks_dir = decode_original_hooks_dir(repo_root, raw);
    let hook_binary = record.hook_binary.as_deref().map(Path::new);
    let mut sources = vec![original_hooks_dir.clone()];
    if let Some(main) = main_checkout(repo_root)? {
        sources.push(decode_original_hooks_dir(&main, raw));
    }

    // Track which pass-through shims should exist so stale ones are removed.
    let mut active_passthroughs: HashSet<String> = HashSet::new();
    if record.secret_scan {
        for (name, mode) in git_hooks::COMMIT_HOOKS {
            let scan = secret_scan_block(hook_binary, mode, "");
            let shim = build_passthrough_shim(repo_root, &original_hooks_dir, name, &scan);
            write_executable_script(&target.join(name), &shim)?;
            active_passthroughs.insert(name.to_string());
        }
    }
    for source in &sources {
        let entries = match std::fs::read_dir(source) {
            Ok(entries) => entries,
            // No such folder, so no hooks to pass on.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
            Err(e) => {
                return Err(format!(
                    "could not read your hooks folder {}: {e}",
                    source.display()
                ))
            }
        };
        for entry in entries {
            let entry = entry.map_err(|e| {
                format!("could not read your hooks folder {}: {e}", source.display())
            })?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name == "pre-push"
                || name.starts_with('.')
                || active_passthroughs.contains(&name)
                || !is_runnable_hook(&entry.path())
            {
                continue;
            }
            let shim = build_passthrough_shim(repo_root, &original_hooks_dir, &name, "");
            write_executable_script(&target.join(&name), &shim)?;
            active_passthroughs.insert(name);
        }
    }

    // Remove stale pass-through shims that were previously generated by Waylode
    // when the corresponding hook no longer exists in the original hooks dir.
    if let Ok(entries) = std::fs::read_dir(target) {
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            // A dotted name is the record, or a file another process is writing.
            if name == "pre-push" || name.starts_with('.') || active_passthroughs.contains(&name) {
                continue;
            }
            let path = entry.path();
            if let Ok(content) = std::fs::read_to_string(&path) {
                if content.contains(PASSTHROUGH_MARKER) {
                    let _ = std::fs::remove_file(&path);
                }
            }
        }
    }

    // The `pre-push` collision-gate shim, last: a folder that has it is whole.
    let pre_push_script = build_pre_push_shim(
        repo_root,
        hook_binary,
        &original_hooks_dir,
        record.secret_scan,
    );
    write_executable_script(&target.join("pre-push"), &pre_push_script)
}

/// Materializes the Waylode `pre-push` collision-gate shim directory under
/// `path_layout::state_dir()` without modifying tracked repository hook
/// files, and activates local `core.hooksPath` pointing to the shim
/// directory after persisting the previous setting in shim metadata.
///
/// Enforces repository trust via [`TrustedRepoRoot::require`] before writing
/// shims or modifying local Git configuration.
/// Returns the path of the generated `pre-push` shim script.
pub fn install_pre_push_hook(
    repo_root: &Path,
    hook_binary: Option<&Path>,
) -> Result<PathBuf, String> {
    install_pre_push_hook_with_options(repo_root, hook_binary, true, false)
}

/// Materializes the Waylode `pre-push` collision-gate shim directory under
/// `path_layout::state_dir()` and, when `activate` is `true`, sets local
/// `core.hooksPath` to the shim directory after recording the prior
/// hooks setting. An installation that still points into the runtime folder is
/// moved over.
///
/// `secret_scan` adds the secret scan of commits, commit messages and pushes. An
/// active installation that has it keeps it until it is uninstalled.
///
/// Enforces repository trust via [`TrustedRepoRoot::require`].
pub fn install_pre_push_hook_with_options(
    repo_root: &Path,
    hook_binary: Option<&Path>,
    activate: bool,
    secret_scan: bool,
) -> Result<PathBuf, String> {
    let trusted = TrustedRepoRoot::require(repo_root).map_err(|e| e.into_message())?;
    let shim_dir = materialize_shims(&trusted, hook_binary, secret_scan, true)?;
    if activate {
        let shim_str = shim_dir.to_string_lossy().into_owned();
        let out = git_captured_with_stdin_timeout(
            trusted.path(),
            &["config", "--local", "core.hooksPath", &shim_str],
            b"",
            Duration::from_secs(2),
        )
        .map_err(|e| format!("could not activate core.hooksPath: {}", e.into_message()))?;
        if !out.success {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "could not activate core.hooksPath: {}",
                stderr.trim()
            ));
        }
    }
    Ok(shim_dir.join("pre-push"))
}

/// Whether `candidate` is one of the folders Waylode keeps this repository's
/// shims in, now or in an earlier build.
fn is_any_shim_dir(candidate: &Path, shim_dir: &Path, legacy_dir: &Path) -> bool {
    same_path(candidate, shim_dir)
        || same_path(candidate, legacy_dir)
        || shim_dir
            .file_name()
            .and_then(std::ffi::OsStr::to_str)
            .is_some_and(|hash| is_shim_dir_of(candidate, hash))
}

/// Whether a missing hook folder may be made at `path`: git runs what is in it,
/// so nobody else may own, or write into, the folder it is made in. `/tmp`, where
/// a build without a runtime folder once put it, is such a place.
fn may_create_at(path: &Path) -> Result<(), String> {
    let exists = |dir: &&Path| std::fs::symlink_metadata(dir).is_ok();
    let Some(there) = path.ancestors().find(exists) else {
        return Err(format!("{} cannot be made", path.display()));
    };
    #[cfg(not(unix))]
    let _ = there;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt as _;
        let meta = std::fs::metadata(there)
            .map_err(|e| format!("could not stat {}: {e}", there.display()))?;
        // SAFETY: `geteuid` takes nothing and cannot fail.
        if !meta.is_dir() || meta.uid() != unsafe { libc::geteuid() } || meta.mode() & 0o002 != 0 {
            return Err(format!(
                "the hook folder {} is missing and is not made again, because others can write to {}; run `waylode-hook install-pre-push`",
                path.display(),
                there.display()
            ));
        }
    }
    Ok(())
}

/// Makes a missing Waylode hook folder again, at exactly the path
/// `core.hooksPath` names, from what was recorded, and writes stale hook files
/// again ([`hook_files_are_stale`]), naming the program [`program_to_name`]
/// picks with `hook_binary` offered. Never writes git config: only a person's install or uninstall command moves an
/// installation. `Ok(Some(_))` says what was done, `Ok(None)` that there was
/// nothing to do.
///
/// An installation of an earlier build is in the runtime folder, and its record
/// goes with it at the next logout, so a copy is kept in the state folder. One
/// that is there already is never replaced.
pub(crate) fn settle_hooks_folder(
    trusted_repo: &TrustedRepoRoot,
    hook_binary: Option<&Path>,
) -> Result<Option<String>, HooksProblem> {
    let _writing = writing_hooks();
    let repo_root = trusted_repo.path();
    let shim_dir = shim_hooks_dir(repo_root)?;
    let legacy_dir = legacy_shim_hooks_dir(repo_root)?;
    let Some(local) = local_hooks_path(repo_root)? else {
        return Ok(None);
    };
    let active = decode_original_hooks_dir(repo_root, &local);
    if !is_any_shim_dir(&active, &shim_dir, &legacy_dir) {
        return Ok(None);
    }
    let kept = record_beside(&shim_dir);
    let keep = |record: &HooksShimMetadata| -> Result<(), String> {
        if read_record(&kept)?.is_some() {
            return Ok(());
        }
        ensure_owner_only_parent(&kept)?;
        write_record(&kept, record)
    };
    let mut stale = false;
    let mut scans = false;
    let mut named = None;
    if is_runnable_hook(&active.join("pre-push")) {
        // Whole. Without a record there is nothing to keep, and its hooks run.
        let Some(record) = find_record(&[&active])? else {
            return Ok(None);
        };
        keep(&record)?;
        let recorded = record
            .hook_binary
            .clone()
            .map(PathBuf::from)
            .or_else(|| named_in_files(&active));
        scans = record.secret_scan;
        stale = hook_files_are_stale(&active, &record, recorded.as_deref(), hook_binary);
        if !stale {
            return Ok(None);
        }
        let out_of_date = format!(
            "the Git hook files in {} are out of date, so the secret scan can stop a commit or let one through unscanned",
            active.display()
        );
        let reinstall = "run `waylode-hook install-pre-push --secret-scan`";
        match program_to_name(recorded.as_deref(), hook_binary, scans) {
            Naming::Name(path) => named = Some(path),
            // The collision check alone says at the push that it did not run.
            Naming::NoProgram if !scans => return Ok(None),
            // A program that was only slow is tried again, with nothing to tell.
            Naming::NoProgram if hook_binary.is_none() && claude_hook::helper_may_be_there() => {
                return Err(format!("{out_of_date}; waylode-hook did not answer just now").into());
            }
            Naming::NoProgram => {
                return Err(HooksProblem::ActNeeded(format!(
                    "{out_of_date}. They are not written again, because no waylode-hook was found. Reinstall Waylode, then {reinstall}"
                )));
            }
            Naming::TooOld(old) => {
                return Err(HooksProblem::ActNeeded(format!(
                    "{out_of_date}. They are not written again: {} is too old for the current hook files, and the running Waylode is a development build, which does not take over an installation. Update the installed Waylode, or to use this build {reinstall} with it",
                    old.display()
                )));
            }
            Naming::NoAnswer => {
                return Err(format!("{out_of_date}; waylode-hook did not answer just now").into());
            }
        }
    }
    let state = if stale { "out of date" } else { "missing" };

    let effective = resolve_hooks_dir(repo_root)?;
    if !same_path(&effective, &active) {
        let message = differs_from_shared(repo_root, &effective);
        return Err(if scans {
            HooksProblem::ActNeeded(message)
        } else {
            message.into()
        });
    }
    let mut record = recorded_original(repo_root, &active, &shim_dir, &legacy_dir)?;
    // With the files gone, only the record says what they ran.
    let named = named.or_else(|| {
        let recorded = record.hook_binary.as_deref().map(Path::new);
        match program_to_name(recorded, hook_binary, record.secret_scan) {
            Naming::Name(path) => Some(path),
            _ => None,
        }
    });
    record.name_hook_binary(named);
    let tracked = record
        .original_hooks_dir
        .as_deref()
        .is_some_and(|raw| !Path::new(raw).is_absolute());
    if tracked && main_checkout(repo_root)?.is_none() {
        let message = format!(
            "the hook folder {} is {state} and is not made again: your hooks are tracked files, and this repository has no main checkout to take their names from. Run `waylode-hook install-pre-push` in the checkout that has them",
            active.display()
        );
        return Err(if stale && !scans {
            message.into()
        } else {
            HooksProblem::ActNeeded(message)
        });
    }
    may_create_at(&active)?;
    keep(&record)?;
    ensure_owner_only_dir(&active)?;
    write_shim_metadata(&active, &record)?;
    write_shim_scripts(&active, repo_root, &record)?;
    Ok(Some(format!(
        "the Git hook files of {} were {state} and are written again in {}",
        repo_root.display(),
        active.display()
    )))
}

/// [`settle_hooks_folder`] for a repository somebody opened. What it returns is
/// for them: hooks that stay missing or out of date until they act. Anything
/// that may pass by itself is only logged, and a repository that is not trusted
/// is left as it is.
#[cfg(feature = "gui")]
pub(crate) fn settle_opened_repo(repo_path: &Path) -> Option<String> {
    if !may_use_shims(repo_path) {
        return None;
    }
    let trusted = TrustedRepoRoot::require(repo_path).ok()?;
    match settle_and_log(&trusted) {
        Err(HooksProblem::OriginalUnknown(problem) | HooksProblem::ActNeeded(problem)) => {
            Some(problem)
        }
        Err(HooksProblem::NotNow(_)) | Ok(()) => None,
    }
}

/// Reads the config file before asking git, so opening a repository that has
/// nothing to do with this costs no process. A file that cannot be read is asked
/// about.
fn may_use_shims(repo_path: &Path) -> bool {
    let Ok(common) = resolve_git_common_dir(repo_path) else {
        return false;
    };
    std::fs::read(common.join("config")).map_or(true, |raw| {
        raw.windows(SHIM_BASE.len())
            .any(|part| part == SHIM_BASE.as_bytes())
    })
}

fn settle_and_log(trusted: &TrustedRepoRoot) -> Result<(), HooksProblem> {
    let hook = claude_hook::identified_binary()
        .inspect_err(|why| log::warn!(target: "hooks", "no waylode-hook to name: {why}"))
        .ok();
    match settle_hooks_folder(trusted, hook.as_deref()) {
        Ok(None) => Ok(()),
        Ok(Some(done)) => {
            log::info!(target: "hooks", "{done}");
            Ok(())
        }
        Err(problem) => {
            let message = String::from(problem.clone());
            log::error!(target: "hooks", "{}: {message}", trusted.path().display());
            Err(problem)
        }
    }
}

/// Settles every approved repository when Waylode starts. The list is a bounded
/// one ([`crate::repository_trust::approved_checkouts`] logs what it left out),
/// so the app also settles a repository when it is opened.
pub fn settle_hooks_folders_in_background() {
    if let Err(error) =
        crate::supervisor::spawn_once("hooks-folder-settle", "Git hook folder check", || {
            for repo in crate::repository_trust::approved_checkouts() {
                if !may_use_shims(&repo) {
                    continue;
                }
                if let Ok(trusted) = TrustedRepoRoot::require(&repo) {
                    // Logged there; the app says it when the repository is opened.
                    let _ = settle_and_log(&trusted);
                }
            }
        })
    {
        log::warn!(target: "hooks", "the Git hook folders were not checked: {error}");
    }
}

/// Deactivates the Waylode `pre-push` shim when local `core.hooksPath` points
/// to a Waylode shim directory, now or an earlier build's, restoring the previous local
/// `core.hooksPath` recorded in shim metadata (or unsetting `core.hooksPath`
/// when none was previously configured). Returns the restored `core.hooksPath`
/// value, if any. Refuses, changing nothing, when no record says what to restore.
///
/// Enforces repository trust via [`TrustedRepoRoot::require`].
pub fn uninstall_pre_push_hook(repo_root: &Path) -> Result<Option<String>, String> {
    let trusted = TrustedRepoRoot::require(repo_root).map_err(|e| e.into_message())?;
    let repo_root = trusted.path();
    let shim_dir = shim_hooks_dir(repo_root)?;
    let legacy_dir = legacy_shim_hooks_dir(repo_root)?;
    let is_shim = |raw: &str| {
        let candidate = decode_original_hooks_dir(repo_root, raw);
        is_any_shim_dir(&candidate, &shim_dir, &legacy_dir)
    };
    let current = local_hooks_path(repo_root)?;
    let Some(active) = current.as_deref().filter(|raw| is_shim(raw)) else {
        return Ok(current);
    };
    let active_dir = decode_original_hooks_dir(repo_root, active);
    let record = find_record(&[&active_dir, &shim_dir, &legacy_dir])?
        .ok_or_else(|| lost_record(&active_dir))?;
    let prev = record
        .previous_local_hooks_path
        .filter(|prev| !prev.trim().is_empty() && !is_shim(prev));
    if let Some(ref previous) = prev {
        let out = git_captured_with_stdin_timeout(
            repo_root,
            &["config", "--local", "core.hooksPath", previous],
            b"",
            Duration::from_secs(2),
        )
        .map_err(|e| format!("could not restore core.hooksPath: {}", e.into_message()))?;
        if !out.success {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!(
                "could not restore core.hooksPath: {}",
                stderr.trim()
            ));
        }
    } else {
        let out = git_captured_with_stdin_timeout(
            repo_root,
            &["config", "--local", "--unset", "core.hooksPath"],
            b"",
            Duration::from_secs(2),
        )
        .map_err(|e| format!("could not unset core.hooksPath: {}", e.into_message()))?;
        if !out.success {
            let stderr = String::from_utf8_lossy(&out.stderr);
            return Err(format!("could not unset core.hooksPath: {}", stderr.trim()));
        }
    }
    Ok(prev)
}

// Unix only, so Windows has no test coverage of this module.
#[cfg(all(test, unix))]
mod tests {
    use super::git_hooks::SKIP_SCAN_ENV;
    use super::*;
    use crate::procguard::LockedSpawn;
    use crate::test_support::{git_in, git_repo};

    fn read_local_hooks_path_config(root: &Path) -> Option<String> {
        local_hooks_path(root).unwrap()
    }

    #[test]
    fn clean_repo_passes_pre_push_collision_check() {
        let repo = git_repo();
        let report = check_collisions(repo.path(), None, DEFAULT_PRE_PUSH_BUDGET);
        assert!(report.ok, "{report:?}");
        assert!(report.clean, "{report:?}");
        assert_eq!(report.exit_code(), 0);
    }

    #[test]
    fn committed_divergence_and_declared_symbol_claims_fail_pre_push_check() {
        let repo = git_repo();
        let root = repo.path();
        std::fs::write(root.join("shared.rs"), "pub fn alpha() -> i32 { 1 }\n").unwrap();
        git_in(root, &["add", "shared.rs"]);
        git_in(root, &["commit", "-m", "initial shared"]);

        let sibling_dir = tempfile::tempdir().unwrap();
        let sibling_wt = sibling_dir.path().join("wt-codex");
        git_in(
            root,
            &[
                "worktree",
                "add",
                "-b",
                "feat/codex-branch",
                sibling_wt.to_str().unwrap(),
            ],
        );

        // Both worktrees commit conflicting edits to `shared.rs`.
        std::fs::write(root.join("shared.rs"), "pub fn alpha() -> i32 { 10 }\n").unwrap();
        git_in(root, &["add", "shared.rs"]);
        git_in(root, &["commit", "-m", "main edit"]);

        std::fs::write(
            sibling_wt.join("shared.rs"),
            "pub fn alpha() -> i32 { 20 }\n",
        )
        .unwrap();
        git_in(&sibling_wt, &["add", "shared.rs"]);
        git_in(&sibling_wt, &["commit", "-m", "codex edit"]);

        // Also register a live lane claim with symbols from the sibling worktree.
        let common = resolve_git_common_dir(root).unwrap();
        let lanes_dir = common.join("gitpulse").join("lanes");
        std::fs::create_dir_all(&lanes_dir).unwrap();
        let now = claims::now_ms();
        let claims_json = serde_json::json!({
            "version": 1,
            "lanes": [{
                "agent_id": "gemini-lane",
                "branch": "feat/codex-branch",
                "worktree_path": sibling_wt.to_string_lossy(),
                "sparse_cone": [],
                "claimed_files": ["shared.rs"],
                "claimed_symbols": ["alpha"],
                "updated_at_ms": now,
                "expires_at_ms": now + 60_000,
                "session_id": "sess-gemini"
            }]
        });
        std::fs::write(
            lanes_dir.join("claims.json"),
            serde_json::to_string_pretty(&claims_json).unwrap(),
        )
        .unwrap();

        let report = check_collisions(root, None, DEFAULT_PRE_PUSH_BUDGET);
        assert_eq!(report.exit_code(), 1, "{report:?}");
        assert!(!report.clean);
        assert!(
            !report.committed_divergences.is_empty(),
            "committed divergence must be caught: {report:?}"
        );
        assert!(
            report.committed_divergences[0].merge_conflict,
            "quarantined merge-tree must report conflict: {report:?}"
        );
        assert!(
            report
                .declared_claim_conflicts
                .iter()
                .any(|c| c.run_id == "lane:gemini-lane" && c.claimed_symbols == vec!["alpha"]),
            "declared symbol claim must be reported: {report:?}"
        );
        let text = report.format_human();
        assert!(text.contains("feat/codex-branch"), "{text}");
        assert!(text.contains("lane:gemini-lane"), "{text}");
        assert!(text.contains("alpha"), "{text}");
    }

    #[test]
    fn install_pre_push_hook_is_idempotent_and_preserves_existing_user_hook() {
        let _serial = crate::test_support::env::env_serial();
        let repo = git_repo();
        let hooks_dir = resolve_hooks_dir(repo.path()).unwrap();
        std::fs::create_dir_all(&hooks_dir).unwrap();
        let pre_push_path = hooks_dir.join("pre-push");
        let original_user_hook = "#!/usr/bin/env bash\necho user-hook\n";
        std::fs::write(&pre_push_path, original_user_hook).unwrap();

        let fake_bin = Path::new("/opt/waylode/waylode-hook");
        let installed = install_pre_push_hook(repo.path(), Some(fake_bin)).unwrap();
        let expected_shim = shim_hooks_dir(repo.path()).unwrap().join("pre-push");
        assert_eq!(installed, expected_shim);
        // Existing user hook must never be modified on disk.
        assert_eq!(
            std::fs::read_to_string(&pre_push_path).unwrap(),
            original_user_hook
        );

        let first = std::fs::read_to_string(&installed).unwrap();
        assert!(first.contains(HOOK_MARKER_START), "{first}");
        assert!(
            first.contains("waylode_hook='/opt/waylode/waylode-hook'\n"),
            "{first}"
        );
        assert!(first.contains("\"$waylode_hook\" pre-push"), "{first}");
        assert!(first.contains("exec \"$orig_hook\" \"$@\""), "{first}");

        // Second install is idempotent.
        install_pre_push_hook(repo.path(), Some(fake_bin)).unwrap();
        let second = std::fs::read_to_string(&installed).unwrap();
        assert_eq!(
            second.matches(HOOK_MARKER_START).count(),
            1,
            "managed block must not duplicate: {second}"
        );
        assert_eq!(first, second);
    }

    #[test]
    fn tracked_githooks_stay_clean_and_shim_chains_gate_stdin_args_and_other_hooks() {
        let _serial = crate::test_support::env::env_serial();
        use std::io::Write as _;
        use std::os::unix::fs::PermissionsExt as _;
        use std::process::{Command, Stdio};

        let repo = git_repo();
        let root = repo.path();
        let githooks = root.join(".githooks");
        std::fs::create_dir_all(&githooks).unwrap();

        let trace_dir = tempfile::tempdir().unwrap();
        let downstream_args_file = trace_dir.path().join("downstream_args.txt");
        let downstream_stdin_file = trace_dir.path().join("downstream_stdin.txt");
        let downstream_ran_file = trace_dir.path().join("downstream_ran.txt");
        let pre_commit_ran_file = trace_dir.path().join("pre_commit_ran.txt");

        // Mirror GitPulse's own tracked `.githooks/pre-push` that omits `set -e`
        // and terminates with `exit $status`.
        let tracked_pre_push = githooks.join("pre-push");
        let pre_push_body = format!(
            "#!/usr/bin/env bash\n\
             echo ran > {}\n\
             printf '%s\\n' \"$*\" > {}\n\
             cat > {}\n\
             status=0\n\
             exit $status\n",
            posix_single_quote(&downstream_ran_file.to_string_lossy()),
            posix_single_quote(&downstream_args_file.to_string_lossy()),
            posix_single_quote(&downstream_stdin_file.to_string_lossy()),
        );
        std::fs::write(&tracked_pre_push, &pre_push_body).unwrap();
        std::fs::set_permissions(&tracked_pre_push, std::fs::Permissions::from_mode(0o755))
            .unwrap();

        let tracked_pre_commit = githooks.join("pre-commit");
        let pre_commit_body = format!(
            "#!/usr/bin/env bash\necho pre-commit-ok > {}\nexit 0\n",
            posix_single_quote(&pre_commit_ran_file.to_string_lossy()),
        );
        std::fs::write(&tracked_pre_commit, &pre_commit_body).unwrap();
        std::fs::set_permissions(&tracked_pre_commit, std::fs::Permissions::from_mode(0o755))
            .unwrap();

        git_in(root, &["add", ".githooks"]);
        git_in(root, &["commit", "-m", "add tracked hooks"]);
        git_in(root, &["config", "core.hooksPath", ".githooks"]);

        // 1. Failing waylode-hook aborts immediately without running downstream `.githooks/pre-push`
        //    and leaves `git status` completely clean.
        let failing_hook = trace_dir.path().join("waylode-hook-fail");
        std::fs::write(
            &failing_hook,
            "#!/usr/bin/env bash\necho blocked >&2\nexit 1\n",
        )
        .unwrap();
        std::fs::set_permissions(&failing_hook, std::fs::Permissions::from_mode(0o755)).unwrap();

        let trusted = TrustedRepoRoot::require(root).unwrap();
        let shim_dir = materialize_hooks_shim_dir(&trusted, Some(&failing_hook)).unwrap();
        assert_eq!(shim_dir, shim_hooks_dir(root).unwrap());
        assert!(
            !legacy_shim_hooks_dir(root).unwrap().exists(),
            "session shims must not create <git-common-dir>/waylode-hooks"
        );
        let dir_mode = std::fs::metadata(&shim_dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700, "runtime shim dir must be owner-only 0700");
        assert_eq!(
            std::fs::read_to_string(&tracked_pre_push).unwrap(),
            pre_push_body,
            "tracked .githooks/pre-push must never be mutated"
        );
        let status_out = Command::new("git")
            .current_dir(root)
            .args(["status", "--porcelain"])
            .output_locked()
            .unwrap();
        assert!(
            status_out.stdout.is_empty(),
            "working tree must remain clean: {}",
            String::from_utf8_lossy(&status_out.stdout)
        );

        let mut fail_child = Command::new(shim_dir.join("pre-push"))
            .current_dir(root)
            .args(["origin", "https://example.test/repo.git"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_locked()
            .unwrap();
        fail_child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(b"refs/heads/main 1111 refs/heads/main 0000\n")
            .unwrap();
        let fail_output = fail_child.wait_with_output().unwrap();
        assert_eq!(fail_output.status.code(), Some(1));
        assert!(
            !downstream_ran_file.exists(),
            "downstream pre-push must NOT run when collision gate fails"
        );

        // 2. Passing waylode-hook chains to `.githooks/pre-push` with stdin and args preserved.
        let passing_hook = trace_dir.path().join("waylode-hook-pass");
        std::fs::write(&passing_hook, "#!/usr/bin/env bash\nexit 0\n").unwrap();
        std::fs::set_permissions(&passing_hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        // The hook files keep the program they name while it is there and only
        // gives no answer, as this one does; one that is gone is replaced.
        std::fs::remove_file(&failing_hook).unwrap();

        let shim_dir = materialize_hooks_shim_dir(&trusted, Some(&passing_hook)).unwrap();
        let ref_line = "refs/heads/main 1111111111111111111111111111111111111111 refs/heads/main 0000000000000000000000000000000000000000\n";
        let mut pass_child = Command::new(shim_dir.join("pre-push"))
            .current_dir(root)
            .args(["origin", "https://example.test/repo.git"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn_locked()
            .unwrap();
        pass_child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(ref_line.as_bytes())
            .unwrap();
        let pass_output = pass_child.wait_with_output().unwrap();
        assert!(
            pass_output.status.success(),
            "passing gate + downstream must succeed: {}",
            String::from_utf8_lossy(&pass_output.stderr)
        );
        assert!(downstream_ran_file.exists());
        assert_eq!(
            std::fs::read_to_string(&downstream_args_file)
                .unwrap()
                .trim(),
            "origin https://example.test/repo.git"
        );
        assert_eq!(
            std::fs::read_to_string(&downstream_stdin_file).unwrap(),
            ref_line,
            "stdin ref lines must be forwarded intact to downstream pre-push"
        );

        // 3. Other repository hooks (`pre-commit`) still execute when `GIT_CONFIG_COUNT`
        //    points `core.hooksPath` at `<git-common-dir>/waylode-hooks`.
        assert!(shim_dir.join("pre-commit").is_file());
        std::fs::write(root.join("hello.txt"), "hello\n").unwrap();
        git_in(root, &["add", "hello.txt"]);
        let commit_out = Command::new("git")
            .current_dir(root)
            .env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "core.hooksPath")
            .env("GIT_CONFIG_VALUE_0", &shim_dir)
            .args(["commit", "-m", "verify pre-commit passthrough"])
            .output_locked()
            .unwrap();
        assert!(
            commit_out.status.success(),
            "git commit with shim core.hooksPath failed: {}",
            String::from_utf8_lossy(&commit_out.stderr)
        );
        assert!(
            pre_commit_ran_file.exists(),
            "pre-commit hook in .githooks must still run via pass-through shim"
        );
    }

    #[test]
    fn resolve_hooks_dir_honors_worktree_and_prevents_self_chaining() {
        let _serial = crate::test_support::env::env_serial();
        let repo = git_repo();
        let root = repo.path();
        std::fs::create_dir_all(root.join(".githooks")).unwrap();
        git_in(root, &["config", "core.hooksPath", ".githooks"]);

        let resolved = resolve_hooks_dir(root).unwrap();
        assert!(
            same_path(&resolved, root.join(".githooks")),
            "expected .githooks, got {}",
            resolved.display()
        );

        // Linked worktree also resolves `.githooks` via `git rev-parse --git-path hooks`.
        let wt_parent = tempfile::tempdir().unwrap();
        let wt_path = wt_parent.path().join("wt-linked");
        git_in(
            root,
            &[
                "worktree",
                "add",
                "-b",
                "feat/hooks-check",
                wt_path.to_str().unwrap(),
            ],
        );
        let wt_resolved = resolve_hooks_dir(&wt_path).unwrap();
        assert!(
            wt_resolved.ends_with(".githooks"),
            "linked worktree must honor core.hooksPath: {}",
            wt_resolved.display()
        );

        // Pointing core.hooksPath directly at the shim dir must never self-chain,
        // and a shim that leaves the person's own hooks out must not be written:
        // with no record of them, this is refused.
        let trusted = TrustedRepoRoot::require(root).unwrap();
        let shim_dir = shim_hooks_dir(root).unwrap();
        git_in(
            root,
            &["config", "core.hooksPath", shim_dir.to_str().unwrap()],
        );
        let refused =
            materialize_hooks_shim_dir(&trusted, Some(Path::new("/opt/waylode/waylode-hook")))
                .unwrap_err();
        assert!(refused.contains("no record"), "{refused}");
        assert!(!shim_dir.exists());
    }

    #[test]
    fn disjoint_file_push_passes_and_conflicting_file_push_blocks_with_sibling_declared_claim() {
        let repo = git_repo();
        let root = repo.path();
        std::fs::write(root.join("base.rs"), "pub fn base() {}\n").unwrap();
        git_in(root, &["add", "base.rs"]);
        git_in(root, &["commit", "-m", "initial"]);
        let base_oid = String::from_utf8_lossy(
            &git_captured_with_stdin_timeout(
                root,
                &["rev-parse", "HEAD"],
                b"",
                Duration::from_secs(2),
            )
            .unwrap()
            .stdout,
        )
        .trim()
        .to_owned();

        let wt_dir = tempfile::tempdir().unwrap();
        let wt_a = wt_dir.path().join("wt-a");
        let wt_b = wt_dir.path().join("wt-b");
        git_in(
            root,
            &["worktree", "add", "-b", "feat/a", wt_a.to_str().unwrap()],
        );
        git_in(
            root,
            &["worktree", "add", "-b", "feat/b", wt_b.to_str().unwrap()],
        );

        // Agent B holds an active declared claim on `b.rs`.
        let common = resolve_git_common_dir(root).unwrap();
        let lanes_dir = common.join("gitpulse").join("lanes");
        std::fs::create_dir_all(&lanes_dir).unwrap();
        let now = claims::now_ms();
        let claims_json = serde_json::json!({
            "version": 1,
            "lanes": [{
                "agent_id": "agent-b",
                "branch": "feat/b",
                "worktree_path": wt_b.to_string_lossy(),
                "sparse_cone": [],
                "claimed_files": ["b.rs"],
                "claimed_symbols": ["beta"],
                "updated_at_ms": now,
                "expires_at_ms": now + 60_000,
                "session_id": "sess-b"
            }]
        });
        std::fs::write(
            lanes_dir.join("claims.json"),
            serde_json::to_string_pretty(&claims_json).unwrap(),
        )
        .unwrap();

        // Agent A commits `a.rs` (disjoint from `b.rs`).
        std::fs::write(wt_a.join("a.rs"), "pub fn a() {}\n").unwrap();
        git_in(&wt_a, &["add", "a.rs"]);
        git_in(&wt_a, &["commit", "-m", "add a.rs"]);
        let oid_a = String::from_utf8_lossy(
            &git_captured_with_stdin_timeout(
                &wt_a,
                &["rev-parse", "HEAD"],
                b"",
                Duration::from_secs(2),
            )
            .unwrap()
            .stdout,
        )
        .trim()
        .to_owned();

        // 1. Existing remote ref update pushing `a.rs` passes cleanly.
        let ref_update_a = format!("refs/heads/feat/a {oid_a} refs/heads/feat/a {base_oid}\n");
        let report =
            check_collisions_for_push(&wt_a, None, Some(&ref_update_a), DEFAULT_PRE_PUSH_BUDGET);
        assert_eq!(report.exit_code(), 0, "{report:?}");
        assert!(report.declared_claim_conflicts.is_empty(), "{report:?}");

        // 2. New-branch push (all-zero remote OID) pushing `a.rs` passes cleanly.
        let zero = "0".repeat(40);
        let new_branch_a = format!("refs/heads/feat/a {oid_a} refs/heads/feat/a {zero}\n");
        let report_new =
            check_collisions_for_push(&wt_a, None, Some(&new_branch_a), DEFAULT_PRE_PUSH_BUDGET);
        assert_eq!(report_new.exit_code(), 0, "{report_new:?}");
        assert!(
            report_new.declared_claim_conflicts.is_empty(),
            "{report_new:?}"
        );

        // 3. Standalone `check_collisions` on `wt_a` also scopes to local dirty + HEAD-vs-base (`a.rs`).
        let report_local = check_collisions(&wt_a, None, DEFAULT_PRE_PUSH_BUDGET);
        assert_eq!(report_local.exit_code(), 0, "{report_local:?}");

        // 4. Ref deletion (all-zero local OID) never triggers false declared-claim blocks.
        let delete_ref = format!("(delete) {zero} refs/heads/feat/old {base_oid}\n");
        let report_del =
            check_collisions_for_push(&wt_a, None, Some(&delete_ref), DEFAULT_PRE_PUSH_BUDGET);
        assert_eq!(report_del.exit_code(), 0, "{report_del:?}");

        // 5. Agent A commits `b.rs` -> pushing `b.rs` fails with exit code 1.
        std::fs::write(wt_a.join("b.rs"), "pub fn beta() {}\n").unwrap();
        git_in(&wt_a, &["add", "b.rs"]);
        git_in(&wt_a, &["commit", "-m", "touch b.rs"]);
        let oid_b = String::from_utf8_lossy(
            &git_captured_with_stdin_timeout(
                &wt_a,
                &["rev-parse", "HEAD"],
                b"",
                Duration::from_secs(2),
            )
            .unwrap()
            .stdout,
        )
        .trim()
        .to_owned();
        let ref_update_b = format!("refs/heads/feat/a {oid_b} refs/heads/feat/a {oid_a}\n");
        let report_conflict =
            check_collisions_for_push(&wt_a, None, Some(&ref_update_b), DEFAULT_PRE_PUSH_BUDGET);
        assert_eq!(report_conflict.exit_code(), 1, "{report_conflict:?}");
        assert!(
            report_conflict
                .declared_claim_conflicts
                .iter()
                .any(|c| c.path == "b.rs" && c.run_id == "lane:agent-b"),
            "{report_conflict:?}"
        );

        // 6. Invalid local OID fails closed with exit code 2 (never silent clean pass).
        let bad_oid = "deadbeef".repeat(5);
        let bad_ref = format!("refs/heads/feat/a {bad_oid} refs/heads/feat/a {base_oid}\n");
        let report_bad =
            check_collisions_for_push(&wt_a, None, Some(&bad_ref), DEFAULT_PRE_PUSH_BUDGET);
        assert_eq!(report_bad.exit_code(), 2, "{report_bad:?}");
        assert!(!report_bad.ok, "{report_bad:?}");
        assert!(!report_bad.incomplete_reasons.is_empty(), "{report_bad:?}");
    }

    #[test]
    fn install_pre_push_activates_hooks_path_preserves_chaining_across_rematerialize_and_uninstall_restores(
    ) {
        let _serial = crate::test_support::env::env_serial();
        use std::os::unix::fs::PermissionsExt as _;
        use std::process::Command;

        let repo = git_repo();
        let root = repo.path();
        let githooks = root.join(".githooks");
        std::fs::create_dir_all(&githooks).unwrap();

        let trace_dir = tempfile::tempdir().unwrap();
        let pre_commit_ran = trace_dir.path().join("pre_commit_ran.txt");
        let pre_push_path = githooks.join("pre-push");
        std::fs::write(&pre_push_path, "#!/usr/bin/env bash\nexit 0\n").unwrap();
        std::fs::set_permissions(&pre_push_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        let pre_commit_path = githooks.join("pre-commit");
        std::fs::write(
            &pre_commit_path,
            format!(
                "#!/usr/bin/env bash\necho ok > {}\nexit 0\n",
                posix_single_quote(&pre_commit_ran.to_string_lossy())
            ),
        )
        .unwrap();
        std::fs::set_permissions(&pre_commit_path, std::fs::Permissions::from_mode(0o755)).unwrap();

        git_in(root, &["add", ".githooks"]);
        git_in(root, &["commit", "-m", "add custom hooks"]);
        git_in(root, &["config", "--local", "core.hooksPath", ".githooks"]);

        let fake_bin = Path::new("/opt/waylode/waylode-hook");
        let installed = install_pre_push_hook(root, Some(fake_bin)).unwrap();
        let shim_dir = shim_hooks_dir(root).unwrap();
        assert_eq!(installed, shim_dir.join("pre-push"));
        assert_eq!(
            read_local_hooks_path_config(root).as_deref(),
            Some(shim_dir.to_string_lossy().as_ref()),
            "install_pre_push_hook must activate local core.hooksPath"
        );

        // Repeated re-materialization while core.hooksPath already points to shim_dir
        // must keep BOTH pre-push chaining and pre-commit pass-through shims intact.
        let trusted = TrustedRepoRoot::require(root).unwrap();
        materialize_hooks_shim_dir(&trusted, Some(fake_bin)).unwrap();
        materialize_hooks_shim_dir(&trusted, Some(fake_bin)).unwrap();
        let shim_content = std::fs::read_to_string(shim_dir.join("pre-push")).unwrap();
        assert!(
            shim_content.contains(".githooks/pre-push"),
            "pre-push chaining must survive repeated re-materialization: {shim_content}"
        );
        assert!(
            shim_dir.join("pre-commit").is_file(),
            "pre-commit pass-through shim must survive repeated re-materialization"
        );

        // Plain `git commit` (without GIT_CONFIG_COUNT) runs `.githooks/pre-commit` through the shim.
        std::fs::write(root.join("note.txt"), "hello\n").unwrap();
        git_in(root, &["add", "note.txt"]);
        let commit_out = Command::new("git")
            .current_dir(root)
            .args(["commit", "-m", "test activated hooksPath"])
            .output_locked()
            .unwrap();
        assert!(
            commit_out.status.success(),
            "git commit failed: {}",
            String::from_utf8_lossy(&commit_out.stderr)
        );
        assert!(
            pre_commit_ran.exists(),
            "pre-commit pass-through must execute"
        );

        // Uninstall restores the previous `.githooks` value cleanly.
        let restored = uninstall_pre_push_hook(root).unwrap();
        assert_eq!(restored.as_deref(), Some(".githooks"));
        assert_eq!(
            read_local_hooks_path_config(root).as_deref(),
            Some(".githooks")
        );

        // Repo with no prior core.hooksPath unsets cleanly on uninstall.
        let plain_repo = git_repo();
        install_pre_push_hook(plain_repo.path(), Some(fake_bin)).unwrap();
        assert!(read_local_hooks_path_config(plain_repo.path()).is_some());
        let restored_plain = uninstall_pre_push_hook(plain_repo.path()).unwrap();
        assert_eq!(restored_plain, None);
        assert_eq!(read_local_hooks_path_config(plain_repo.path()), None);
    }

    #[cfg(unix)]
    #[test]
    fn install_and_uninstall_refuse_untrusted_repos_and_uninstall_handles_legacy_dir() {
        let _serial = crate::test_support::env::env_serial();
        use std::process::Command;

        // Create an untrusted repository (without calling test_support::git_repo(),
        // which auto-trusts).
        let untrusted = tempfile::tempdir().unwrap();
        let init_out = Command::new("git")
            .current_dir(untrusted.path())
            .args(["init", "-q"])
            .output_locked()
            .unwrap();
        assert!(init_out.status.success());

        let fake_bin = Path::new("/opt/waylode/waylode-hook");
        let install_err =
            install_pre_push_hook_with_options(untrusted.path(), Some(fake_bin), true, false)
                .expect_err("install_pre_push_hook must refuse untrusted repo");
        assert!(
            install_err.contains(crate::repository_trust::REQUIRED),
            "expected trust refusal, got: {install_err}"
        );
        assert!(
            !legacy_shim_hooks_dir(untrusted.path()).unwrap().exists(),
            "untrusted install must not create legacy shim dir"
        );
        assert!(
            !shim_hooks_dir(untrusted.path()).unwrap().exists(),
            "untrusted install must not create runtime shim dir"
        );

        let uninstall_err = uninstall_pre_push_hook(untrusted.path())
            .expect_err("uninstall_pre_push_hook must refuse untrusted repo");
        assert!(
            uninstall_err.contains(crate::repository_trust::REQUIRED),
            "expected trust refusal, got: {uninstall_err}"
        );

        // Legacy `<git-common-dir>/waylode-hooks` installation is still deactivated
        // cleanly by `uninstall_pre_push_hook`, restoring prior `core.hooksPath`.
        let legacy_repo = git_repo();
        let root = legacy_repo.path();
        let legacy_dir = legacy_shim_hooks_dir(root).unwrap();
        std::fs::create_dir_all(&legacy_dir).unwrap();
        let legacy_meta = HooksShimMetadata {
            version: 1,
            previous_local_hooks_path: Some(".githooks".to_owned()),
            original_hooks_dir: Some(".githooks".to_owned()),
            secret_scan: false,
            hook_binary: None,
        };
        write_shim_metadata(&legacy_dir, &legacy_meta).unwrap();
        git_in(
            root,
            &[
                "config",
                "--local",
                "core.hooksPath",
                legacy_dir.to_str().unwrap(),
            ],
        );

        let restored = uninstall_pre_push_hook(root).unwrap();
        assert_eq!(restored.as_deref(), Some(".githooks"));
        assert_eq!(
            read_local_hooks_path_config(root).as_deref(),
            Some(".githooks")
        );
    }

    /// Waylode's guard is a `pre-push` hook, which no call in a lane starts, so
    /// it alone never makes an agent's work wait for a person's commit. A hook
    /// of the person's that it passes on still does.
    #[cfg(unix)]
    #[test]
    fn the_guard_alone_is_no_hook_a_lane_would_run() {
        use std::os::unix::fs::PermissionsExt as _;
        let _folders = Folders::new();
        let repo = git_repo();
        install_pre_push_hook(repo.path(), None).unwrap();
        assert!(crate::engine::lane_hooks::unattended_hooks(repo.path()).is_empty());

        let own = git_repo();
        let hook = own.path().join(".git/hooks/pre-commit");
        std::fs::create_dir_all(hook.parent().unwrap()).unwrap();
        std::fs::write(&hook, "#!/bin/sh\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        install_pre_push_hook(own.path(), None).unwrap();
        assert_eq!(
            crate::engine::lane_hooks::unattended_hooks(own.path()),
            ["pre-commit"]
        );
    }

    /// Separate state and runtime folders, as on Linux. On macOS they are one, so
    /// a test that does not name them proves nothing here.
    struct Folders {
        root: tempfile::TempDir,
        _env: crate::test_support::env::EnvBinding<'static>,
    }

    impl Folders {
        fn new() -> Self {
            let root = tempfile::tempdir().unwrap();
            let env =
                crate::test_support::env::bind_env_owned(crate::test_support::env::env_serial())
                    .set("WAYLODE_STATE_DIR", root.path().join("state"))
                    .set("WAYLODE_RUNTIME_DIR", root.path().join("run"));
            Self { root, _env: env }
        }

        /// What an earlier build left: hook files and their record in the runtime
        /// folder, and git pointed at them.
        fn earlier_install(&self, repo: &Path, previous: Option<&str>) -> PathBuf {
            let common = resolve_git_common_dir(repo).unwrap();
            let dir = self
                .root
                .path()
                .join("run")
                .join(SHIM_BASE)
                .join(common_dir_hash(&common));
            std::fs::create_dir_all(&dir).unwrap();
            let original = match previous {
                Some(previous) => previous.to_owned(),
                None => common.join("hooks").to_string_lossy().into_owned(),
            };
            let record = HooksShimMetadata {
                version: 1,
                previous_local_hooks_path: previous.map(str::to_owned),
                original_hooks_dir: Some(original),
                secret_scan: false,
                hook_binary: None,
            };
            std::fs::write(
                dir.join(SHIM_METADATA_FILE),
                serde_json::to_string(&record).unwrap(),
            )
            .unwrap();
            write_executable_script(&dir.join("pre-push"), "#!/bin/sh\nexit 0\n").unwrap();
            git_in(repo, &["config", "core.hooksPath", dir.to_str().unwrap()]);
            dir
        }
    }

    /// A repository whose own `.githooks/pre-commit` writes `ran`.
    fn repo_with_own_hooks(ran: &Path) -> tempfile::TempDir {
        let repo = git_repo();
        let hooks = repo.path().join(".githooks");
        std::fs::create_dir_all(&hooks).unwrap();
        write_executable_script(
            &hooks.join("pre-commit"),
            &format!(
                "#!/bin/sh\necho ran > {}\n",
                posix_single_quote(&ran.to_string_lossy())
            ),
        )
        .unwrap();
        repo
    }

    fn own_hook_runs(repo: &Path, ran: &Path) -> bool {
        let _ = std::fs::remove_file(ran);
        git_in(repo, &["commit", "--allow-empty", "-m", "try the hooks"]);
        ran.exists()
    }

    #[test]
    fn the_hook_folder_outlives_the_runtime_folder() {
        use std::os::unix::fs::PermissionsExt as _;
        let folders = Folders::new();
        let ran = folders.root.path().join("ran");
        let repo = repo_with_own_hooks(&ran);
        let root = repo.path();
        git_in(root, &["config", "core.hooksPath", ".githooks"]);
        let shim = install_pre_push_hook(root, None).unwrap();
        assert!(
            shim.starts_with(folders.root.path().join("state")),
            "{shim:?}"
        );
        let dir = shim.parent().unwrap();
        for private in [dir, dir.parent().unwrap()] {
            let mode = std::fs::metadata(private).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o700, "{private:?}");
        }

        // Logging out empties the runtime folder.
        let _ = std::fs::remove_dir_all(folders.root.path().join("run"));
        assert!(own_hook_runs(root, &ran));
        assert_eq!(
            uninstall_pre_push_hook(root).unwrap().as_deref(),
            Some(".githooks")
        );
    }

    /// The background run (or opening the repository) on an old installation,
    /// before and after a logout: git config is not touched, and the hooks run.
    fn rebuilt_in_place_without_writing_config(run: impl Fn(&Path)) {
        let folders = Folders::new();
        let ran = folders.root.path().join("ran");
        let repo = repo_with_own_hooks(&ran);
        let root = repo.path();
        let old = folders.earlier_install(root, Some(".githooks"));
        let config = std::fs::read(root.join(".git/config")).unwrap();

        run(root);
        assert!(!shim_hooks_dir(root).unwrap().exists(), "not moved");
        std::fs::remove_dir_all(folders.root.path().join("run")).unwrap();
        assert!(!own_hook_runs(root, &ran), "git runs nothing now");
        run(root);
        assert!(old.join("pre-push").is_file());
        assert!(own_hook_runs(root, &ran));
        assert_eq!(std::fs::read(root.join(".git/config")).unwrap(), config);

        // The person's command moves it.
        install_pre_push_hook(root, None).unwrap();
        assert_eq!(
            read_local_hooks_path_config(root),
            Some(shim_hooks_dir(root).unwrap().to_string_lossy().into_owned())
        );
        std::fs::remove_dir_all(folders.root.path().join("run")).unwrap();
        assert!(own_hook_runs(root, &ran));
        assert_eq!(
            uninstall_pre_push_hook(root).unwrap().as_deref(),
            Some(".githooks")
        );
    }

    #[test]
    fn the_background_run_rebuilds_in_place_and_writes_no_git_config() {
        rebuilt_in_place_without_writing_config(|root| {
            settle_hooks_folder(&TrustedRepoRoot::require(root).unwrap(), None).unwrap();
        });
    }

    #[cfg(feature = "gui")]
    #[test]
    fn opening_a_repository_rebuilds_in_place_and_writes_no_git_config() {
        rebuilt_in_place_without_writing_config(|root| {
            assert_eq!(settle_opened_repo(root), None);
        });
    }

    #[test]
    fn a_rebuild_from_a_checkout_without_a_tracked_hook_keeps_that_hook() {
        let folders = Folders::new();
        let ran = folders.root.path().join("ran");
        let repo = repo_with_own_hooks(&ran);
        let root = repo.path();
        git_in(root, &["commit", "--allow-empty", "-m", "base"]);
        // `.githooks` is in the main checkout only.
        let linked = folders.root.path().join("linked");
        git_in(
            root,
            &["worktree", "add", "-b", "side", linked.to_str().unwrap()],
        );
        crate::test_support::trust_repo(&linked);
        assert!(!linked.join(".githooks").exists());
        git_in(root, &["config", "core.hooksPath", ".githooks"]);
        install_pre_push_hook(root, None).unwrap();
        std::fs::remove_dir_all(shim_hooks_dir(root).unwrap()).unwrap();

        let trusted = TrustedRepoRoot::require(&linked).unwrap();
        assert!(settle_hooks_folder(&trusted, None).unwrap().is_some());
        assert!(own_hook_runs(root, &ran));
    }

    #[test]
    fn a_config_that_cannot_be_read_is_not_a_lost_record() {
        let folders = Folders::new();
        let repo = git_repo();
        let root = repo.path();
        folders.earlier_install(root, Some(".githooks"));
        let trusted = TrustedRepoRoot::require(root).unwrap();
        std::fs::write(root.join(".git/config"), "[core\n").unwrap();
        assert!(matches!(
            settle_hooks_folder(&trusted, None),
            Err(HooksProblem::NotNow(_))
        ));
    }

    #[test]
    fn a_missing_folder_is_not_made_where_others_can_write() {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("waylode-hooks/0123");
        assert_eq!(may_create_at(&target), Ok(()));
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o777)).unwrap();
        assert!(may_create_at(&target).is_err());
    }

    #[test]
    fn making_a_folder_in_the_git_folder_leaves_the_git_folder_as_it_is() {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &Path| std::fs::metadata(path).unwrap().permissions().mode() & 0o777;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o775)).unwrap();
        let oldest = dir.path().join(SHIM_BASE);
        ensure_owner_only_dir(&oldest).unwrap();
        assert_eq!((mode(dir.path()), mode(&oldest)), (0o775, 0o700));
        // Waylode's own folder is closed to others, also when it was open.
        std::fs::set_permissions(&oldest, std::fs::Permissions::from_mode(0o755)).unwrap();
        ensure_owner_only_dir(&oldest.join("0123")).unwrap();
        assert_eq!(mode(&oldest), 0o700);
    }

    /// A second name for the old file still has the old record: it was replaced,
    /// not written over, so a write that stops halfway cannot damage it.
    #[test]
    fn a_record_is_replaced_and_never_written_over() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("record.json");
        let record = |previous: &str| HooksShimMetadata {
            version: 1,
            previous_local_hooks_path: Some(previous.to_owned()),
            original_hooks_dir: Some(previous.to_owned()),
            secret_scan: false,
            hook_binary: None,
        };
        write_record(&path, &record("old")).unwrap();
        let old = dir.path().join("old.json");
        std::fs::hard_link(&path, &old).unwrap();
        write_record(&path, &record("new")).unwrap();
        assert_eq!(read_record(&old).unwrap(), Some(record("old")));
        assert_eq!(read_record(&path).unwrap(), Some(record("new")));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 2);
    }

    #[test]
    fn uninstalling_an_installation_in_the_runtime_folder_restores_the_previous_path() {
        let folders = Folders::new();
        for previous in [Some(".githooks"), None] {
            let repo = git_repo();
            folders.earlier_install(repo.path(), previous);
            assert_eq!(
                uninstall_pre_push_hook(repo.path()).unwrap().as_deref(),
                previous
            );
            assert_eq!(
                read_local_hooks_path_config(repo.path()).as_deref(),
                previous
            );
        }
    }

    #[test]
    fn a_hook_folder_that_is_gone_comes_back_from_the_record() {
        let folders = Folders::new();
        let ran = folders.root.path().join("ran");
        let repo = repo_with_own_hooks(&ran);
        let root = repo.path();
        git_in(root, &["config", "core.hooksPath", ".githooks"]);
        install_pre_push_hook(root, None).unwrap();
        std::fs::remove_dir_all(shim_hooks_dir(root).unwrap()).unwrap();
        assert!(!own_hook_runs(root, &ran), "git runs nothing now");

        let trusted = TrustedRepoRoot::require(root).unwrap();
        assert!(settle_hooks_folder(&trusted, None).unwrap().is_some());
        assert!(own_hook_runs(root, &ran));
        assert_eq!(
            uninstall_pre_push_hook(root).unwrap().as_deref(),
            Some(".githooks")
        );
    }

    /// The folder was emptied at logout and its record with it. Nobody knows what
    /// the person had, so every way in says that and nothing is guessed.
    #[test]
    fn a_lost_record_is_said_and_never_replaced_by_a_guess() {
        let folders = Folders::new();
        let repo = git_repo();
        let root = repo.path();
        let gone = folders.earlier_install(root, Some(".githooks"));
        std::fs::remove_dir_all(folders.root.path().join("run")).unwrap();

        let trusted = TrustedRepoRoot::require(root).unwrap();
        let settled = settle_hooks_folder(&trusted, None).unwrap_err();
        assert!(matches!(settled, HooksProblem::OriginalUnknown(_)));
        for said in [
            String::from(settled),
            install_pre_push_hook(root, None).unwrap_err(),
            uninstall_pre_push_hook(root).unwrap_err(),
        ] {
            assert!(
                said.contains("no record") && said.contains("git config --local core.hooksPath"),
                "{said}"
            );
        }
        assert_eq!(
            read_local_hooks_path_config(root).as_deref(),
            Some(gone.to_str().unwrap())
        );
        assert!(!shim_hooks_dir(root).unwrap().exists());

        // Doing what it says puts everything right.
        git_in(root, &["config", "--local", "core.hooksPath", ".githooks"]);
        install_pre_push_hook(root, None).unwrap();
        assert_eq!(
            uninstall_pre_push_hook(root).unwrap().as_deref(),
            Some(".githooks")
        );
    }

    /// A repository whose shared config names `.githooks`, and a linked worktree
    /// with a hooks folder of its own.
    fn repo_and_worktree_with_own_hooks(
        folders: &Folders,
        ran: &Path,
    ) -> (tempfile::TempDir, PathBuf) {
        let repo = repo_with_own_hooks(ran);
        let root = repo.path();
        git_in(root, &["commit", "--allow-empty", "-m", "base"]);
        git_in(root, &["config", "extensions.worktreeConfig", "true"]);
        let linked = folders.root.path().join("linked");
        git_in(
            root,
            &["worktree", "add", "-b", "side", linked.to_str().unwrap()],
        );
        crate::test_support::trust_repo(&linked);
        git_in(
            &linked,
            &["config", "--worktree", "core.hooksPath", ".own-hooks"],
        );
        (repo, linked)
    }

    /// The shared config and the linked worktree's own.
    fn both_configs(linked: &Path) -> (Vec<u8>, Vec<u8>) {
        let (own, common) = crate::repository_trust::git_directories(linked).unwrap();
        (
            std::fs::read(common.join("config")).unwrap(),
            std::fs::read(own.join("config.worktree")).unwrap(),
        )
    }

    #[test]
    fn a_worktree_with_its_own_hooks_never_replaces_what_is_recorded_for_all() {
        let folders = Folders::new();
        let ran = folders.root.path().join("ran");
        let (repo, linked) = repo_and_worktree_with_own_hooks(&folders, &ran);
        let root = repo.path();
        let trusted = TrustedRepoRoot::require(&linked).unwrap();
        let shim_dir = shim_hooks_dir(root).unwrap();
        let refused = |why: &str| {
            for said in [
                String::from(settle_hooks_folder(&trusted, None).unwrap_err()),
                install_pre_push_hook(&linked, None).unwrap_err(),
            ] {
                assert!(said.contains("every checkout"), "{why}: {said}");
            }
        };

        // An installation of an earlier build. Its record is kept as it is.
        let old = folders.earlier_install(root, Some(".githooks"));
        let record = find_record(&[&old]).unwrap();
        let configs = both_configs(&linked);
        assert_eq!(settle_hooks_folder(&trusted, None), Ok(None));
        assert_eq!(find_record(&[&shim_dir]).unwrap(), record);
        std::fs::remove_dir_all(&old).unwrap();
        refused("earlier install");
        assert_eq!(find_record(&[&shim_dir]).unwrap(), record);
        assert_eq!(both_configs(&linked), configs);
        assert!(!old.exists());
        assert!(!shim_dir.exists());

        // Installed by this build, and the folder is gone.
        install_pre_push_hook(root, None).unwrap();
        std::fs::remove_dir_all(&shim_dir).unwrap();
        let record = std::fs::read(record_beside(&shim_dir)).unwrap();
        let configs = both_configs(&linked);
        refused("folder gone");
        assert_eq!(std::fs::read(record_beside(&shim_dir)).unwrap(), record);
        assert_eq!(both_configs(&linked), configs);
        assert!(!shim_dir.exists());

        // Not installed at all: the worktree's folder is not everybody's either.
        git_in(root, &["config", "--local", "core.hooksPath", ".githooks"]);
        let configs = both_configs(&linked);
        let said = install_pre_push_hook(&linked, None).unwrap_err();
        assert!(said.contains("every checkout"), "{said}");
        assert_eq!(std::fs::read(record_beside(&shim_dir)).unwrap(), record);
        assert_eq!(both_configs(&linked), configs);
    }

    #[test]
    fn the_main_checkout_settles_beside_a_worktree_with_its_own_hooks() {
        let folders = Folders::new();
        let ran = folders.root.path().join("ran");
        let (repo, linked) = repo_and_worktree_with_own_hooks(&folders, &ran);
        let root = repo.path();
        let trusted = TrustedRepoRoot::require(root).unwrap();
        let shim_dir = shim_hooks_dir(root).unwrap();
        let old = folders.earlier_install(root, Some(".githooks"));
        let configs = both_configs(&linked);

        assert_eq!(settle_hooks_folder(&trusted, None), Ok(None));
        let record = std::fs::read(record_beside(&shim_dir)).unwrap();
        std::fs::remove_dir_all(&old).unwrap();
        assert!(settle_hooks_folder(&trusted, None).unwrap().is_some());
        let read = find_record(&[&old]).unwrap().unwrap();
        assert_eq!(read.original_hooks_dir.as_deref(), Some(".githooks"));
        assert_eq!(read.previous_local_hooks_path.as_deref(), Some(".githooks"));
        assert_eq!(std::fs::read(record_beside(&shim_dir)).unwrap(), record);
        assert_eq!(both_configs(&linked), configs);
        assert!(own_hook_runs(root, &ran));
    }

    /// Runs git in `repo`, with the variable that leaves the scan out if `skip`.
    fn git_output(repo: &Path, args: &[&str], skip: bool) -> std::process::Output {
        let mut git = std::process::Command::new("git");
        crate::test_support::pin_git(&mut git);
        git.current_dir(repo).args(args);
        if skip {
            git.env(SKIP_SCAN_ENV, "1");
        }
        git.output_locked().unwrap()
    }

    #[test]
    fn the_secret_scan_is_installed_on_request_and_kept_until_uninstalled() {
        let folders = Folders::new();
        let ran = folders.root.path().join("ran");
        let repo = repo_with_own_hooks(&ran);
        let root = repo.path();
        git_in(root, &["config", "core.hooksPath", ".githooks"]);
        let calls = folders.root.path().join("calls");
        let hook = folders.root.path().join("waylode-hook");
        let answer = |refused: &str| {
            let body = format!(
                "#!/bin/sh\necho \"$*\" >> {}\nif [ \"$1\" = {refused} ]; then echo \"waylode-secret-scan refused $1\"; exit 1; fi\necho \"waylode-secret-scan passed $1\"\n",
                posix_single_quote(&calls.to_string_lossy())
            );
            write_executable_script(&hook, &body).unwrap();
        };
        let commit = ["commit", "--allow-empty", "-m", "try"];

        // Without the flag there is no scan.
        answer("git-pre-commit");
        let shim = install_pre_push_hook(root, Some(&hook)).unwrap();
        let folder = shim.parent().unwrap();
        assert!(!folder.join("commit-msg").exists());
        assert!(git_output(root, &commit, false).status.success());
        assert!(!calls.exists());

        install_pre_push_hook_with_options(root, Some(&hook), true, true).unwrap();
        let _ = std::fs::remove_file(&ran);
        assert!(!git_output(root, &commit, false).status.success());
        assert!(!ran.exists(), "a refused commit runs none of their hooks");
        assert!(git_output(root, &commit, true).status.success());
        assert!(ran.exists(), "skipping the scan keeps their own hook");
        answer("git-commit-msg");
        assert!(!git_output(root, &commit, false).status.success());
        let seen = std::fs::read_to_string(&calls).unwrap();
        let message = seen.lines().last().unwrap();
        assert!(message.starts_with("git-commit-msg --repo "), "{seen}");
        assert!(message.ends_with("COMMIT_EDITMSG"), "{seen}");

        // A later plain install and a rebuilt folder keep it.
        install_pre_push_hook(root, Some(&hook)).unwrap();
        let trusted = TrustedRepoRoot::require(root).unwrap();
        materialize_hooks_shim_dir(&trusted, Some(&hook)).unwrap();
        std::fs::remove_dir_all(folder).unwrap();
        assert!(settle_hooks_folder(&trusted, Some(&hook))
            .unwrap()
            .is_some());
        assert!(!git_output(root, &commit, false).status.success());

        // A push hands the scan git's arguments and ref lines.
        answer("git-pre-push");
        let remote = tempfile::tempdir().unwrap();
        git_in(remote.path(), &["init", "--bare", "-q"]);
        let url = remote.path().to_str().unwrap();
        git_in(root, &["remote", "add", "origin", url]);
        let push = ["push", "origin", "HEAD:refs/heads/topic"];
        assert!(!git_output(root, &push, false).status.success());
        let seen = std::fs::read_to_string(&calls).unwrap();
        assert!(
            seen.lines()
                .last()
                .unwrap()
                .ends_with(&format!(" origin {url}")),
            "{seen}"
        );

        // A scan that cannot start refuses and says how to go on.
        std::fs::remove_file(&hook).unwrap();
        let refused = git_output(root, &commit, false);
        assert!(!refused.status.success());
        let said = String::from_utf8_lossy(&refused.stderr);
        assert!(said.contains(SKIP_SCAN_ENV), "{said}");

        uninstall_pre_push_hook(root).unwrap();
        answer("git-pre-commit");
        assert!(git_output(root, &commit, false).status.success());
        install_pre_push_hook(root, Some(&hook)).unwrap();
        assert!(!folder.join("commit-msg").exists(), "uninstalling ends it");
        assert!(git_output(root, &commit, false).status.success());
    }

    /// Git goes on only when the program the hook files name says the scan
    /// passed, and no program found on `PATH` stands in for it.
    #[test]
    fn git_goes_on_only_when_the_named_program_says_the_scan_passed() {
        let folders = Folders::new();
        let ran = folders.root.path().join("ran");
        let repo = repo_with_own_hooks(&ran);
        let root = repo.path();
        let remote = tempfile::tempdir().unwrap();
        git_in(remote.path(), &["init", "--bare", "-q"]);
        git_in(
            root,
            &["remote", "add", "origin", remote.path().to_str().unwrap()],
        );
        let dir = folders.root.path().join("it's \"a\" dir");
        std::fs::create_dir_all(&dir).unwrap();
        let hook = dir.join("waylode-hook");
        let stand_in = |path: &Path, body: &str| {
            write_executable_script(path, &format!("#!/bin/sh\n{body}\n")).unwrap();
        };
        let healthy = "echo \"waylode-secret-scan passed $1\"";
        stand_in(&hook, healthy);
        install_pre_push_hook_with_options(root, Some(&hook), true, true).unwrap();

        let commit = ["commit", "--allow-empty", "-m", "try"];
        let push = ["push", "origin", "HEAD:refs/heads/topic"];
        let refused = |args: &[&str], why: &str| {
            let output = git_output(root, args, false);
            let said = String::from_utf8_lossy(&output.stderr);
            assert!(!output.status.success(), "{} went through: {said}", args[0]);
            for part in [
                "Stopped: the secret scan did not run.",
                why,
                "uninstall-pre-push",
            ] {
                assert!(said.contains(part), "{part}: {said}");
            }
        };
        assert!(git_output(root, &commit, false).status.success());
        assert!(git_output(root, &push, false).status.success());
        git_in(root, &["commit", "--allow-empty", "-m", "more"]);

        for old in ["echo 'unknown hook subcommand' >&2", "echo '{}'", "exit 0"] {
            stand_in(&hook, old);
            refused(&commit, "did not say that the scan passed");
            refused(&push, "did not say that the scan passed");
        }

        // Gone, with a program of the name on PATH that would answer.
        std::fs::remove_file(&hook).unwrap();
        let on_path = folders.root.path().join("on-path");
        std::fs::create_dir_all(&on_path).unwrap();
        stand_in(&on_path.join("waylode-hook"), healthy);
        let mut git = std::process::Command::new("git");
        crate::test_support::pin_git(&mut git);
        git.current_dir(root)
            .args(commit)
            .env("PATH", crate::test_support::prepend_path_dir(&on_path));
        let output = git.output_locked().unwrap();
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(!output.status.success(), "{said}");
        assert!(said.contains("No program that can run is at"), "{said}");

        // A program that does not finish the scan is said to, with the way out.
        for broken in ["exit 3", "kill -9 $$"] {
            stand_in(&hook, broken);
            refused(&commit, "did not finish the scan");
        }
        write_executable_script(&hook, "#!/nonexistent/interpreter\n").unwrap();
        refused(&commit, "did not finish the scan");
        // A scan that refused has said why itself.
        stand_in(
            &hook,
            "echo \"waylode-secret-scan refused $1\"; echo found-it >&2; exit 1",
        );
        let output = git_output(root, &commit, false);
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(
            !output.status.success() && said.contains("found-it"),
            "{said}"
        );
        assert!(!said.contains("did not run"), "{said}");

        // A path that is not absolute would name a file of the checkout.
        let block = secret_scan_block(Some(Path::new("waylode-hook")), "git-pre-commit", "");
        assert!(block.contains("waylode_hook=''"), "{block}");
    }

    /// The collision check is advice: where it cannot run it says so in one line
    /// and the push goes on, and no program on `PATH` is run in its place.
    #[test]
    fn a_collision_check_that_cannot_run_says_so_and_lets_the_push_go() {
        let folders = Folders::new();
        let ran = folders.root.path().join("ran");
        let repo = repo_with_own_hooks(&ran);
        let root = repo.path();
        let remote = tempfile::tempdir().unwrap();
        git_in(remote.path(), &["init", "--bare", "-q"]);
        git_in(
            root,
            &["remote", "add", "origin", remote.path().to_str().unwrap()],
        );
        git_in(root, &["commit", "--allow-empty", "-m", "one"]);
        let hook = folders.root.path().join("waylode-hook");
        write_executable_script(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        install_pre_push_hook(root, Some(&hook)).unwrap();
        std::fs::remove_file(&hook).unwrap();
        let on_path = folders.root.path().join("on-path");
        std::fs::create_dir_all(&on_path).unwrap();
        write_executable_script(&on_path.join("waylode-hook"), "#!/bin/sh\nexit 1\n").unwrap();
        let push = |branch: &str| {
            let mut git = std::process::Command::new("git");
            crate::test_support::pin_git(&mut git);
            git.current_dir(root)
                .args(["push", "origin", branch])
                .env("PATH", crate::test_support::prepend_path_dir(&on_path));
            git.output_locked().unwrap()
        };
        let output = push("HEAD:refs/heads/a");
        let said = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{said}");
        assert_eq!(
            said.matches("the collision check did not run").count(),
            1,
            "{said}"
        );
        // One that answers with a conflict still stops it.
        write_executable_script(&hook, "#!/bin/sh\nexit 1\n").unwrap();
        assert!(!push("HEAD:refs/heads/b").status.success());
    }

    /// Hook files that do not say what they should, or name a program that is
    /// gone, are written again; a rewrite that has no program keeps theirs, and
    /// what cannot be put right is told.
    #[test]
    fn stale_hook_files_are_written_again_or_told() {
        let folders = Folders::new();
        let ran = folders.root.path().join("ran");
        let repo = repo_with_own_hooks(&ran);
        let root = repo.path();
        let hook = folders.root.path().join("waylode-hook");
        write_executable_script(&hook, "#!/bin/sh\nexit 0\n").unwrap();
        let shim = install_pre_push_hook_with_options(root, Some(&hook), true, true).unwrap();
        let pre_commit = shim.parent().unwrap().join("pre-commit");
        let current = std::fs::read_to_string(&pre_commit).unwrap();
        let trusted = TrustedRepoRoot::require(root).unwrap();
        assert_eq!(settle_hooks_folder(&trusted, Some(&hook)), Ok(None));

        write_executable_script(&pre_commit, "#!/bin/sh\nexit 0\n").unwrap();
        let told = settle_hooks_folder(&trusted, None).unwrap_err();
        assert!(matches!(told, HooksProblem::ActNeeded(_)), "{told:?}");
        assert!(String::from(told).contains("not written again"));
        let done = settle_hooks_folder(&trusted, Some(&hook)).unwrap().unwrap();
        assert!(done.contains("out of date"), "{done}");
        assert_eq!(std::fs::read_to_string(&pre_commit).unwrap(), current);

        materialize_hooks_shim_dir(&trusted, None).unwrap();
        assert_eq!(std::fs::read_to_string(&pre_commit).unwrap(), current);

        // The program moved: the files name the one that is running now.
        let moved = folders.root.path().join("moved-waylode-hook");
        std::fs::rename(&hook, &moved).unwrap();
        assert!(settle_hooks_folder(&trusted, Some(&moved))
            .unwrap()
            .is_some());
        let written = std::fs::read_to_string(&pre_commit).unwrap();
        assert!(written.contains(&hook_word(Some(&moved))), "{written}");
        assert_eq!(settle_hooks_folder(&trusted, Some(&moved)), Ok(None));
    }

    /// A `waylode-hook` at `path` that identifies itself, and either answers
    /// the hook files or is from before they asked.
    fn helper(path: &Path, answers: bool) -> PathBuf {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let line = if answers {
            claude_hook_line()
        } else {
            String::new()
        };
        let body = format!(
            "#!/bin/sh\nif [ \"$1\" = --version ]; then printf 'waylode-hook 1\\nsubcommands: collision-guard, command-gate\\n{line}'; exit 0; fi\necho \"waylode-secret-scan passed $1\"\n"
        );
        write_executable_script(path, &body).unwrap();
        path.to_path_buf()
    }

    fn claude_hook_line() -> String {
        format!("{}\\n", crate::hooks::SCAN_ANSWER_LINE)
    }

    /// Leaves the hook files as an earlier build wrote them: the program named in
    /// them only, and no pass line asked for.
    fn as_an_earlier_build_left(folder: &Path, program: &Path) {
        let word = hook_word(Some(program));
        for name in ["pre-push", "pre-commit", "commit-msg"] {
            write_executable_script(
                &folder.join(name),
                &format!("#!/bin/sh\n  waylode_hook={word}\nexit 0\n"),
            )
            .unwrap();
        }
        for path in [folder.join(SHIM_METADATA_FILE), record_beside(folder)] {
            let mut record = read_record(&path).unwrap().unwrap();
            record.hook_binary = None;
            std::fs::write(&path, serde_json::to_string(&record).unwrap()).unwrap();
        }
    }

    /// A development build that is open must not take over an installation's
    /// hook files: not when their form is renewed, and not at an agent start.
    /// Installing with it does, and so does the program they name being gone.
    #[test]
    fn hook_files_keep_their_program_while_it_is_the_hook() {
        let folders = Folders::new();
        let ran = folders.root.path().join("ran");
        let repo = repo_with_own_hooks(&ran);
        let root = repo.path();
        let base = folders.root.path();
        let stable = helper(&base.join("installed/waylode-hook"), true);
        let dev = helper(&base.join("repo/target/debug/waylode-hook"), true);
        let shim = install_pre_push_hook_with_options(root, Some(&stable), true, true).unwrap();
        let folder = shim.parent().unwrap().to_path_buf();
        let trusted = TrustedRepoRoot::require(root).unwrap();
        let names = |program: &Path| {
            let word = format!("waylode_hook={}\n", hook_word(Some(program)));
            ["pre-push", "pre-commit", "commit-msg"].iter().all(|name| {
                std::fs::read_to_string(folder.join(name))
                    .unwrap()
                    .contains(&word)
            })
        };

        assert_eq!(settle_hooks_folder(&trusted, Some(&dev)), Ok(None));
        materialize_hooks_shim_dir(&trusted, Some(&dev)).unwrap();
        assert!(names(&stable), "an agent start took the files over");
        as_an_earlier_build_left(&folder, &stable);
        assert!(settle_hooks_folder(&trusted, Some(&dev)).unwrap().is_some());
        assert!(names(&stable), "renewing the form took the files over");

        // The person asks for it.
        install_pre_push_hook(root, Some(&dev)).unwrap();
        assert!(names(&dev));
        install_pre_push_hook(root, Some(&stable)).unwrap();

        std::fs::remove_file(&stable).unwrap();
        assert!(settle_hooks_folder(&trusted, Some(&dev)).unwrap().is_some());
        assert!(names(&dev), "a program that is gone is replaced");
    }

    /// A healthy program too old for the current hook files gives way only to an
    /// installed app's, never to a build's.
    #[test]
    fn a_program_too_old_for_the_files_is_replaced_only_by_an_installed_one() {
        let folders = Folders::new();
        let ran = folders.root.path().join("ran");
        let repo = repo_with_own_hooks(&ran);
        let root = repo.path();
        let base = folders.root.path();
        let old = helper(&base.join("installed/waylode-hook"), false);
        let dev = helper(&base.join("target-lane/debug/waylode-hook"), true);
        let newer = helper(&base.join("newer/waylode-hook"), true);
        let shim = install_pre_push_hook_with_options(root, Some(&old), true, true).unwrap();
        let folder = shim.parent().unwrap().to_path_buf();
        let trusted = TrustedRepoRoot::require(root).unwrap();
        as_an_earlier_build_left(&folder, &old);
        let before = std::fs::read(folder.join("pre-commit")).unwrap();

        let told = settle_hooks_folder(&trusted, Some(&dev)).unwrap_err();
        assert!(matches!(told, HooksProblem::ActNeeded(_)), "{told:?}");
        assert!(String::from(told).contains("is too old"));
        materialize_hooks_shim_dir(&trusted, Some(&dev)).unwrap();
        assert_eq!(std::fs::read(folder.join("pre-commit")).unwrap(), before);

        assert!(settle_hooks_folder(&trusted, Some(&newer))
            .unwrap()
            .is_some());
        let written = std::fs::read_to_string(folder.join("pre-commit")).unwrap();
        assert!(written.contains(&hook_word(Some(&newer))), "{written}");
    }

    /// A program that did not answer this time is neither replaced nor reported
    /// as missing.
    #[test]
    fn a_program_that_gives_no_answer_is_left_and_nothing_is_told() {
        let folders = Folders::new();
        let ran = folders.root.path().join("ran");
        let repo = repo_with_own_hooks(&ran);
        let root = repo.path();
        let base = folders.root.path();
        let slow = helper(&base.join("installed/waylode-hook"), true);
        let dev = helper(&base.join("repo/target/debug/waylode-hook"), true);
        let shim = install_pre_push_hook_with_options(root, Some(&slow), true, true).unwrap();
        let folder = shim.parent().unwrap().to_path_buf();
        let trusted = TrustedRepoRoot::require(root).unwrap();
        as_an_earlier_build_left(&folder, &slow);
        write_executable_script(&slow, "#!/bin/sh\nkill -9 $$\n").unwrap();
        let before = std::fs::read(folder.join("pre-commit")).unwrap();

        let problem = settle_hooks_folder(&trusted, Some(&dev)).unwrap_err();
        assert!(matches!(problem, HooksProblem::NotNow(_)), "{problem:?}");
        materialize_hooks_shim_dir(&trusted, Some(&dev)).unwrap();
        assert_eq!(std::fs::read(folder.join("pre-commit")).unwrap(), before);

        // The app's own, not answering, is not "no waylode-hook was found",
        // also where the program the files name is gone.
        as_an_earlier_build_left(&folder, &base.join("gone/waylode-hook"));
        let serial = crate::test_support::env::env_serial();
        let env = crate::test_support::env::bind_env(&serial).set("WAYLODE_HOOK_PATH", &slow);
        let problem = settle_hooks_folder(&trusted, None).unwrap_err();
        assert!(matches!(problem, HooksProblem::NotNow(_)), "{problem:?}");
        // Nor are the files written to name it before it has said what it is.
        let before = std::fs::read(folder.join("pre-commit")).unwrap();
        let problem = settle_and_log(&trusted).unwrap_err();
        assert!(matches!(problem, HooksProblem::NotNow(_)), "{problem:?}");
        assert_eq!(std::fs::read(folder.join("pre-commit")).unwrap(), before);
        drop(env);
    }

    /// A record written before the scan existed says nothing about it.
    #[test]
    fn an_earlier_record_has_no_secret_scan() {
        let raw = r#"{"version":1,"previous_local_hooks_path":null,"original_hooks_dir":"x"}"#;
        let record: HooksShimMetadata = serde_json::from_str(raw).unwrap();
        assert!(!record.secret_scan);
    }
}
