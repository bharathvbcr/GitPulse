//! Hybrid DevMap blast-cone pre-filter and quarantined build verification oracle.
//!
//! Compiled only when Cargo feature `research-semantic-collision` is enabled,
//! and executed only when `WAYLODE_RESEARCH_SEMANTIC_ORACLE=1` is set at
//! runtime. When either gate is off, `insights::merge_conflicts` runs unchanged.
//!
//! Why this exists: textual `git merge-tree` misses cross-file semantic build
//! breakages (e.g., lane A changes a function signature in `src/lib.rs` while
//! lane B adds a call site in `src/caller.rs`), whereas running a compiler on
//! every clean merge pair wastes background CPU. Pre-filtering clean disjoint
//! pairs with 1-hop inbound DevMap blast cones (`codeintel::blast::blast_report`)
//! prunes unrelated pairs and restricts quarantined compiler checks to pairs
//! with intersecting dependency cones.
//!
//! Guardrails:
//! - Never mutates `.git/objects`, `.git/index`, or user working trees.
//! - Ephemeral scratch trees are owned by [`QuarantinedScratchTree`] and
//!   deleted on drop (normal exit, error, timeout, or panic unwind).
//! - Only explicit, read-only compiler check commands on an allowlist may run;
//!   arbitrary repository build scripts and test suites are never invoked.
//! - Enforces dedicated background budgets and a strict per-call compiler check
//!   cap (`MAX_SEMANTIC_BUILD_CHECKS = 4`), completely separate from
//!   `merge_conflicts::TOTAL_BUDGET`, `merge_conflicts::PAIR_BUDGET`, and the
//!   interactive `PreToolUse` hook budget.

use crate::codeintel::blast::blast_report;
use crate::engine::object_quarantine::{MergeTreeStream, QuarantinedScratchTree};
use crate::engine::process::{
    find_external_tool, is_run_timeout, run_bounded_capped, with_background_processes,
};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

/// Runtime environment variable that opts into the hybrid semantic oracle when
/// built with `--features research-semantic-collision`.
pub const ENV_FLAG: &str = "WAYLODE_RESEARCH_SEMANTIC_ORACLE";

/// Dedicated wall-clock budget for all semantic verification work in one call,
/// separate from `merge_conflicts::TOTAL_BUDGET` (25s).
pub const SEMANTIC_TOTAL_BUDGET: Duration = Duration::from_secs(60);

/// Dedicated wall-clock budget for one pair's scratch materialization and
/// read-only compiler check, separate from `merge_conflicts::PAIR_BUDGET` (5s).
pub const SEMANTIC_PAIR_BUDGET: Duration = Duration::from_secs(20);

/// Hard cap on compiler invocations per `merge_conflicts_from_lanes` call to
/// protect host CPU and memory.
pub const MAX_SEMANTIC_BUILD_CHECKS: usize = 4;

/// Maximum bytes of compiler diagnostics retained per confirmed semantic
/// conflict.
pub const MAX_DIAGNOSTIC_BYTES: usize = 4096;

/// Upper bound on changed files queried via `blast_report` per lane to keep
/// pre-filtering bounded on large commits.
const MAX_BLAST_SEED_FILES: usize = 32;

/// Output cap handed to `run_bounded_capped` when capturing compiler output.
const MAX_COMPILER_CAPTURE_BYTES: usize = 64 * 1024;

/// Semantic verification outcome for a `MergeCandidate::Clean` disjoint pair.
///
/// Three distinct states: a check that could not complete (timeout, missing
/// toolchain, stale or unavailable DevMap index, or build cap reached) is
/// always [`SemanticVerdict::Unknown`] with an explicit reason, never clean.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "semantic_state", rename_all = "snake_case")]
pub enum SemanticVerdict {
    /// Either pruned by disjoint 1-hop DevMap blast cones or verified by the
    /// allowlisted read-only compiler check in a quarantined scratch tree.
    VerifiedClean {
        pruned_by_blast_cone: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        command: Option<String>,
    },
    /// The allowlisted read-only compiler check failed on the quarantined
    /// merged tree, confirming a cross-file semantic build conflict.
    ConfirmedConflict {
        command: String,
        diagnostics: String,
        blast_overlap_files: Vec<String>,
    },
    /// Semantic status could not be established (timeout, missing toolchain,
    /// stale/unavailable DevMap index, scratch materialization failure, or
    /// per-call compiler cap reached).
    Unknown { reason: String },
}

/// Result of comparing 1-hop DevMap blast cones for two disjoint file sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum BlastConeOutcome {
    /// The 1-hop blast cones intersect on these repository-relative paths.
    Overlap(Vec<String>),
    /// Both cones were computed from a fresh DevMap index and do not intersect.
    Disjoint,
    /// DevMap was unavailable, stale, or could not answer for a changed file.
    Unavailable(String),
}

/// Allowlisted read-only compiler verification command.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct AllowlistedCheck {
    pub(crate) program: &'static str,
    pub(crate) args: Vec<&'static str>,
    pub(crate) label: String,
    pub(crate) is_cargo: bool,
}

/// Returns true only when `WAYLODE_RESEARCH_SEMANTIC_ORACLE=1` is set in the
/// process environment (or overridden by a test hook).
pub fn is_enabled() -> bool {
    #[cfg(test)]
    if let Some(override_val) = test_hooks::enabled_override() {
        return override_val;
    }
    std::env::var(ENV_FLAG).ok().as_deref() == Some("1")
}

/// Per-call state for the hybrid blast-cone pre-filter and quarantined build
/// verifier, memoizing 1-hop `blast_report` queries across pairs in one call.
pub(crate) struct SemanticOracleSession {
    repo_str: String,
    expected_head: Option<String>,
    deadline: Instant,
    pair_budget: Duration,
    max_build_checks: usize,
    build_checks_used: usize,
    blast_cache: HashMap<String, Result<HashSet<String>, String>>,
}

impl SemanticOracleSession {
    /// Creates a session bounded by the dedicated semantic background budgets.
    pub(crate) fn new(repo: &Path, expected_head: Option<String>) -> Self {
        let pair_budget = Self::effective_pair_budget();
        let total_budget = Self::effective_total_budget();
        let max_build_checks = Self::effective_max_build_checks();
        let now = Instant::now();
        Self {
            repo_str: repo.to_string_lossy().into_owned(),
            expected_head,
            deadline: now.checked_add(total_budget).unwrap_or(now),
            pair_budget,
            max_build_checks,
            build_checks_used: 0,
            blast_cache: HashMap::new(),
        }
    }

    fn effective_total_budget() -> Duration {
        #[cfg(test)]
        if let Some(d) = test_hooks::total_budget_override() {
            return d;
        }
        SEMANTIC_TOTAL_BUDGET
    }

    fn effective_pair_budget() -> Duration {
        #[cfg(test)]
        if let Some(d) = test_hooks::pair_budget_override() {
            return d;
        }
        SEMANTIC_PAIR_BUDGET
    }

    fn effective_max_build_checks() -> usize {
        #[cfg(test)]
        if let Some(cap) = test_hooks::max_checks_override() {
            return cap;
        }
        MAX_SEMANTIC_BUILD_CHECKS
    }

    /// Computes whether two disjoint file sets have intersecting 1-hop DevMap
    /// blast cones via `codeintel::blast::blast_report`.
    pub(crate) fn blast_cone_overlap(
        &mut self,
        a_files: &HashSet<String>,
        b_files: &HashSet<String>,
    ) -> BlastConeOutcome {
        let cone_a = match self.cone_for_files(a_files) {
            Ok(cone) => cone,
            Err(reason) => return BlastConeOutcome::Unavailable(reason),
        };
        let cone_b = match self.cone_for_files(b_files) {
            Ok(cone) => cone,
            Err(reason) => return BlastConeOutcome::Unavailable(reason),
        };
        let (small, large) = if cone_a.len() <= cone_b.len() {
            (&cone_a, &cone_b)
        } else {
            (&cone_b, &cone_a)
        };
        let mut overlap: Vec<String> = small
            .iter()
            .filter(|path| large.contains(*path))
            .cloned()
            .collect();
        overlap.sort();
        if overlap.is_empty() {
            BlastConeOutcome::Disjoint
        } else {
            BlastConeOutcome::Overlap(overlap)
        }
    }

    /// Evaluates a `MergeCandidate::Clean` pair whose changed file sets are
    /// disjoint. Returns `None` when the pair is not disjoint or has empty
    /// file sets.
    pub(crate) fn evaluate_clean_pair(
        &mut self,
        stream: &MergeTreeStream,
        tree: &str,
        a_files: &HashSet<String>,
        b_files: &HashSet<String>,
    ) -> Option<SemanticVerdict> {
        if a_files.is_empty() || b_files.is_empty() || !a_files.is_disjoint(b_files) {
            return None;
        }

        let overlap_files = match self.blast_cone_overlap(a_files, b_files) {
            BlastConeOutcome::Disjoint => {
                return Some(SemanticVerdict::VerifiedClean {
                    pruned_by_blast_cone: true,
                    command: None,
                });
            }
            BlastConeOutcome::Unavailable(reason) => {
                return Some(SemanticVerdict::Unknown { reason });
            }
            BlastConeOutcome::Overlap(files) => files,
        };

        if self.build_checks_used >= self.max_build_checks {
            return Some(SemanticVerdict::Unknown {
                reason: format!(
                    "semantic build check cap ({}) reached for this call",
                    self.max_build_checks
                ),
            });
        }
        let remaining_total = self.deadline.saturating_duration_since(Instant::now());
        if remaining_total.is_zero() {
            return Some(SemanticVerdict::Unknown {
                reason: "semantic verification background budget exceeded".into(),
            });
        }

        self.build_checks_used += 1;
        let pair_deadline = Instant::now()
            .checked_add(self.pair_budget)
            .unwrap_or(self.deadline)
            .min(self.deadline);

        let scratch = match stream.materialize_tree(tree, pair_deadline) {
            Ok(scratch) => scratch,
            Err(err) => {
                return Some(SemanticVerdict::Unknown {
                    reason: format!("failed to materialize quarantined tree: {err}"),
                });
            }
        };

        #[cfg(test)]
        test_hooks::record_scratch_path(scratch.root_path());

        let verdict = verify_materialized_tree(&scratch, &overlap_files, pair_deadline);
        drop(scratch);
        Some(verdict)
    }

    fn cone_for_files(&mut self, files: &HashSet<String>) -> Result<HashSet<String>, String> {
        let mut sorted: Vec<&String> = files.iter().collect();
        sorted.sort();
        if sorted.len() > MAX_BLAST_SEED_FILES {
            return Err(format!(
                "lane modified {} files, exceeding blast-cone seed cap ({MAX_BLAST_SEED_FILES})",
                sorted.len()
            ));
        }
        let mut cone = HashSet::new();
        for path in sorted {
            let entry = self.blast_for_file(path)?;
            cone.extend(entry.iter().cloned());
        }
        Ok(cone)
    }

    fn blast_for_file(&mut self, path: &str) -> Result<HashSet<String>, String> {
        if let Some(cached) = self.blast_cache.get(path) {
            return cached.clone();
        }
        let result = self.query_blast_1hop(path);
        self.blast_cache.insert(path.to_string(), result.clone());
        result
    }

    fn query_blast_1hop(&self, path: &str) -> Result<HashSet<String>, String> {
        let payload = blast_report(&self.repo_str, None, Some(path), Some(1));
        if !payload.response.available {
            return Err(payload
                .response
                .reason
                .unwrap_or_else(|| "DevMap blast index unavailable".into()));
        }
        if let (Some(expected), Some(scope)) = (&self.expected_head, &payload.scope) {
            if !scope.indexed_head.is_empty() && scope.indexed_head != *expected {
                return Err(format!(
                    "stale DevMap index: indexed at {} but repository base/HEAD is {}",
                    scope.indexed_head, expected
                ));
            }
        }
        let mut files = HashSet::new();
        files.insert(path.to_string());
        for f in payload.files {
            files.insert(f.path);
        }
        for sym in payload.impacted {
            files.insert(sym.file_path);
        }
        Ok(files)
    }
}

/// Detects an allowlisted, read-only compiler check command for the
/// materialized scratch tree. Arbitrary repository scripts are never permitted.
pub(crate) fn detect_allowlisted_check(worktree: &Path) -> Option<AllowlistedCheck> {
    if worktree.join("Cargo.toml").is_file() {
        return Some(AllowlistedCheck {
            program: "cargo",
            args: vec!["check", "--offline", "--message-format=short"],
            label: "cargo check --offline --message-format=short".into(),
            is_cargo: true,
        });
    }
    if worktree.join("src-tauri").join("Cargo.toml").is_file() {
        return Some(AllowlistedCheck {
            program: "cargo",
            args: vec![
                "check",
                "--offline",
                "--no-default-features",
                "--manifest-path",
                "src-tauri/Cargo.toml",
                "--message-format=short",
            ],
            label:
                "cargo check --offline --no-default-features --manifest-path src-tauri/Cargo.toml"
                    .into(),
            is_cargo: true,
        });
    }
    if worktree.join("rust").join("Cargo.toml").is_file() {
        return Some(AllowlistedCheck {
            program: "cargo",
            args: vec![
                "check",
                "--offline",
                "--manifest-path",
                "rust/Cargo.toml",
                "--message-format=short",
            ],
            label: "cargo check --offline --manifest-path rust/Cargo.toml".into(),
            is_cargo: true,
        });
    }
    if worktree.join("tsconfig.json").is_file() {
        return Some(AllowlistedCheck {
            program: "tsc",
            args: vec!["--noEmit", "--pretty", "false"],
            label: "tsc --noEmit --pretty false".into(),
            is_cargo: false,
        });
    }
    None
}

fn verify_materialized_tree(
    scratch: &QuarantinedScratchTree,
    overlap_files: &[String],
    deadline: Instant,
) -> SemanticVerdict {
    let remaining = deadline.saturating_duration_since(Instant::now());
    if remaining.is_zero() {
        return SemanticVerdict::Unknown {
            reason: "semantic verification deadline exceeded before compiler start".into(),
        };
    }

    #[cfg(test)]
    if let Some(verdict) = test_hooks::run_custom_verifier(scratch, overlap_files, remaining) {
        return verdict;
    }

    let Some(check) = detect_allowlisted_check(scratch.worktree_path()) else {
        return SemanticVerdict::Unknown {
            reason: "no allowlisted read-only compiler check matched materialized tree".into(),
        };
    };

    let Some(binary) = resolve_allowlisted_binary(check.program) else {
        return SemanticVerdict::Unknown {
            reason: format!(
                "allowlisted compiler '{}' is not available on PATH",
                check.program
            ),
        };
    };

    let mut cmd = Command::new(&binary);
    cmd.args(&check.args).current_dir(scratch.worktree_path());
    if check.is_cargo {
        // Isolate Cargo build artifacts strictly inside the ephemeral scratch
        // root so neither the user repository nor shared target dirs are mutated.
        cmd.env("CARGO_TARGET_DIR", scratch.root_path().join("target"));
    }

    let run = with_background_processes(|| {
        run_bounded_capped(
            cmd,
            &check.label,
            remaining,
            None,
            MAX_COMPILER_CAPTURE_BYTES,
        )
    });

    match run {
        Ok(output) => {
            if output.success {
                SemanticVerdict::VerifiedClean {
                    pruned_by_blast_cone: false,
                    command: Some(check.label),
                }
            } else {
                let diagnostics = format_truncated_diagnostics(&output.stderr, &output.stdout);
                SemanticVerdict::ConfirmedConflict {
                    command: check.label,
                    diagnostics,
                    blast_overlap_files: overlap_files.to_vec(),
                }
            }
        }
        Err(err) => {
            let msg = err.into_message();
            let reason = if is_run_timeout(&msg) {
                format!("compiler check '{}' timed out: {msg}", check.label)
            } else {
                format!("compiler check '{}' unavailable: {msg}", check.label)
            };
            SemanticVerdict::Unknown { reason }
        }
    }
}

fn resolve_allowlisted_binary(program: &str) -> Option<PathBuf> {
    if let Some(found) = find_external_tool(program) {
        return Some(PathBuf::from(found));
    }
    let path_var = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path_var) {
        let candidate = dir.join(program);
        if candidate.is_file() {
            return Some(candidate);
        }
    }
    None
}

fn format_truncated_diagnostics(stderr: &[u8], stdout: &[u8]) -> String {
    let mut combined = String::new();
    let stderr_text = String::from_utf8_lossy(stderr);
    let stdout_text = String::from_utf8_lossy(stdout);
    if !stderr_text.trim().is_empty() {
        combined.push_str(stderr_text.trim());
    }
    if !stdout_text.trim().is_empty() {
        if !combined.is_empty() {
            combined.push('\n');
        }
        combined.push_str(stdout_text.trim());
    }
    if combined.len() <= MAX_DIAGNOSTIC_BYTES {
        return combined;
    }
    let mut end = MAX_DIAGNOSTIC_BYTES;
    while end > 0 && !combined.is_char_boundary(end) {
        end -= 1;
    }
    let mut truncated = combined[..end].to_string();
    truncated.push_str("\n...[truncated]");
    truncated
}

#[cfg(test)]
pub(crate) mod test_hooks {
    use super::*;
    use std::cell::RefCell;

    type CustomVerifier =
        Box<dyn Fn(&QuarantinedScratchTree, &[String], Duration) -> SemanticVerdict>;

    thread_local! {
        static ENABLED_OVERRIDE: RefCell<Option<bool>> = const { RefCell::new(None) };
        static TOTAL_BUDGET_OVERRIDE: RefCell<Option<Duration>> = const { RefCell::new(None) };
        static PAIR_BUDGET_OVERRIDE: RefCell<Option<Duration>> = const { RefCell::new(None) };
        static MAX_CHECKS_OVERRIDE: RefCell<Option<usize>> = const { RefCell::new(None) };
        static SCRATCH_PATHS: RefCell<Vec<PathBuf>> = const { RefCell::new(Vec::new()) };
        static CUSTOM_VERIFIER: RefCell<Option<CustomVerifier>> = RefCell::new(None);
    }

    pub(crate) fn enabled_override() -> Option<bool> {
        ENABLED_OVERRIDE.with(|c| *c.borrow())
    }

    pub(crate) fn total_budget_override() -> Option<Duration> {
        TOTAL_BUDGET_OVERRIDE.with(|c| *c.borrow())
    }

    pub(crate) fn pair_budget_override() -> Option<Duration> {
        PAIR_BUDGET_OVERRIDE.with(|c| *c.borrow())
    }

    pub(crate) fn max_checks_override() -> Option<usize> {
        MAX_CHECKS_OVERRIDE.with(|c| *c.borrow())
    }

    pub(crate) fn record_scratch_path(path: &Path) {
        SCRATCH_PATHS.with(|c| c.borrow_mut().push(path.to_path_buf()));
    }

    pub(crate) fn take_scratch_paths() -> Vec<PathBuf> {
        SCRATCH_PATHS.with(|c| std::mem::take(&mut *c.borrow_mut()))
    }

    pub(crate) fn run_custom_verifier(
        scratch: &QuarantinedScratchTree,
        overlap_files: &[String],
        remaining: Duration,
    ) -> Option<SemanticVerdict> {
        CUSTOM_VERIFIER.with(|c| {
            c.borrow()
                .as_ref()
                .map(|f| f(scratch, overlap_files, remaining))
        })
    }

    pub(crate) fn with_oracle_enabled<T>(enabled: bool, f: impl FnOnce() -> T) -> T {
        let prev = ENABLED_OVERRIDE.with(|c| c.replace(Some(enabled)));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        ENABLED_OVERRIDE.with(|c| c.replace(prev));
        match result {
            Ok(v) => v,
            Err(p) => std::panic::resume_unwind(p),
        }
    }

    pub(crate) fn with_budgets<T>(
        total: Option<Duration>,
        pair: Option<Duration>,
        max_checks: Option<usize>,
        f: impl FnOnce() -> T,
    ) -> T {
        let prev_total = TOTAL_BUDGET_OVERRIDE.with(|c| c.replace(total));
        let prev_pair = PAIR_BUDGET_OVERRIDE.with(|c| c.replace(pair));
        let prev_checks = MAX_CHECKS_OVERRIDE.with(|c| c.replace(max_checks));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        TOTAL_BUDGET_OVERRIDE.with(|c| c.replace(prev_total));
        PAIR_BUDGET_OVERRIDE.with(|c| c.replace(prev_pair));
        MAX_CHECKS_OVERRIDE.with(|c| c.replace(prev_checks));
        match result {
            Ok(v) => v,
            Err(p) => std::panic::resume_unwind(p),
        }
    }

    pub(crate) fn with_custom_verifier<T>(
        verifier: impl Fn(&QuarantinedScratchTree, &[String], Duration) -> SemanticVerdict + 'static,
        f: impl FnOnce() -> T,
    ) -> T {
        let prev = CUSTOM_VERIFIER.with(|c| c.replace(Some(Box::new(verifier))));
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(f));
        CUSTOM_VERIFIER.with(|c| c.replace(prev));
        match result {
            Ok(v) => v,
            Err(p) => std::panic::resume_unwind(p),
        }
    }
}
