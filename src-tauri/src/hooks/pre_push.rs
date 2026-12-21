//! Standalone local collision check and installable git `pre-push` gate.
//!
//! Used by agents without native `PreToolUse` edit hooks (Codex, Gemini CLI,
//! OpenCode) and by any developer wanting a deterministic local `pre-push`
//! barrier. Runs strictly against local Git state (`git status`, `git diff-tree`,
//! quarantined `merge-tree`), `file-claims.jsonl`, and `lanes/claims.json` with
//! zero network calls.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde::Serialize;

use crate::engine::git_cli::{git_captured_with_stdin_timeout, resolve_git_common_dir};
use crate::insights::claims::{self, ClaimSource};
use crate::insights::merge_conflicts::{self, CommittedPathDivergence};
use crate::insights::{self, same_path};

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

/// Runs all local collision checks for `repo_root`:
/// 1. Uncommitted edits overlapping sibling worktrees.
/// 2. Active cross-worktree declared file and symbol claims (`file-claims.jsonl` + `lanes/claims.json`).
/// 3. Committed-but-unmerged branch divergence against sibling worktrees using `ObjectQuarantine`.
pub fn check_collisions(
    repo_root: &Path,
    paths_filter: Option<&[String]>,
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

    // 2. Active cross-worktree declared file & symbol claims.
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
                    if explicit_filter
                        .as_ref()
                        .is_some_and(|filter| !filter.contains(&claim.path))
                    {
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

const PASSTHROUGH_MARKER: &str = "# waylode-collision-guard passthrough";

/// Returns the untracked Waylode shim hooks directory (`<git-common-dir>/waylode-hooks`)
/// used for session-scoped `core.hooksPath` hook chaining.
pub fn shim_hooks_dir(repo_root: &Path) -> Result<PathBuf, String> {
    let common = resolve_git_common_dir(repo_root).map_err(|e| e.into_message())?;
    Ok(common.join("waylode-hooks"))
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

fn managed_pre_push_block(hook_binary: Option<&Path>) -> String {
    let invocation = match hook_binary {
        Some(bin) => {
            let quoted = posix_single_quote(&bin.to_string_lossy());
            format!(
                "if [ -x {quoted} ]; then\n  {quoted} pre-push --repo \"$repo_root\" </dev/null\nelif command -v waylode-hook >/dev/null 2>&1; then\n  waylode-hook pre-push --repo \"$repo_root\" </dev/null\nfi"
            )
        }
        None => "if command -v waylode-hook >/dev/null 2>&1; then\n  waylode-hook pre-push --repo \"$repo_root\" </dev/null\nfi".to_string(),
    };
    format!("{HOOK_MARKER_START}\n{invocation}\n{HOOK_MARKER_END}\n")
}

fn build_pre_push_shim(
    repo_root: &Path,
    hook_binary: Option<&Path>,
    original_hooks_dir: Option<&Path>,
) -> String {
    let block = managed_pre_push_block(hook_binary);
    let mut script = format!(
        "#!/usr/bin/env bash\nset -euo pipefail\n\nrepo_root=\"$(git rev-parse --show-toplevel)\"\n{block}"
    );
    if let Some(orig_dir) = original_hooks_dir {
        let assign = hook_target_assignment(repo_root, orig_dir, "pre-push");
        script.push_str(&format!(
            "\n{assign}\nif [ -x \"$orig_hook\" ]; then\n  exec \"$orig_hook\" \"$@\"\nfi\n"
        ));
    }
    script
}

fn build_passthrough_shim(repo_root: &Path, original_hooks_dir: &Path, hook_name: &str) -> String {
    let assign = hook_target_assignment(repo_root, original_hooks_dir, hook_name);
    format!(
        "#!/usr/bin/env bash\n{PASSTHROUGH_MARKER}\nset -euo pipefail\nrepo_root=\"$(git rev-parse --show-toplevel)\"\n{assign}\nif [ -x \"$orig_hook\" ]; then\n  exec \"$orig_hook\" \"$@\"\nfi\n"
    )
}

fn write_executable_script(path: &Path, content: &str) -> Result<(), String> {
    std::fs::write(path, content)
        .map_err(|e| format!("could not write {}: {e}", path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(path)
            .map_err(|e| format!("could not stat {}: {e}", path.display()))?
            .permissions();
        perms.set_mode(perms.mode() | 0o755);
        std::fs::set_permissions(path, perms)
            .map_err(|e| format!("could not chmod {}: {e}", path.display()))?;
    }

    Ok(())
}

/// Materializes an untracked Waylode shim hooks directory at
/// `<git-common-dir>/waylode-hooks` without modifying tracked repository hook
/// files. Generates a `pre-push` shim that runs `waylode-hook pre-push` first
/// (aborting on non-zero exit) and chains to the resolved original `pre-push`
/// hook with stdin and arguments preserved, plus pass-through shims for all
/// other runnable hooks in the resolved original hooks directory.
///
/// Returns the shim hooks directory path (`<git-common-dir>/waylode-hooks`).
pub fn materialize_hooks_shim_dir(
    repo_root: &Path,
    hook_binary: Option<&Path>,
) -> Result<PathBuf, String> {
    let shim_dir = shim_hooks_dir(repo_root)?;
    std::fs::create_dir_all(&shim_dir).map_err(|e| {
        format!(
            "could not create waylode hooks shim directory {}: {e}",
            shim_dir.display()
        )
    })?;

    let resolved_original = resolve_hooks_dir(repo_root)?;
    let original_hooks_dir = if same_path(&resolved_original, &shim_dir) {
        None
    } else {
        Some(resolved_original)
    };

    // Write the `pre-push` collision-gate shim.
    let pre_push_script =
        build_pre_push_shim(repo_root, hook_binary, original_hooks_dir.as_deref());
    write_executable_script(&shim_dir.join("pre-push"), &pre_push_script)?;

    // Track which pass-through shims should exist so stale ones are removed.
    let mut active_passthroughs: HashSet<String> = HashSet::new();
    if let Some(ref orig_dir) = original_hooks_dir {
        if orig_dir.is_dir() {
            if let Ok(entries) = std::fs::read_dir(orig_dir) {
                for entry in entries.flatten() {
                    let path = entry.path();
                    let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                        continue;
                    };
                    if name == "pre-push" || name.starts_with('.') {
                        continue;
                    }
                    if !is_runnable_hook(&path) {
                        continue;
                    }
                    let shim = build_passthrough_shim(repo_root, orig_dir, &name);
                    write_executable_script(&shim_dir.join(&name), &shim)?;
                    active_passthroughs.insert(name);
                }
            }
        }
    }

    // Remove stale pass-through shims that were previously generated by Waylode
    // when the corresponding hook no longer exists in the original hooks dir.
    if let Ok(entries) = std::fs::read_dir(&shim_dir) {
        for entry in entries.flatten() {
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if name == "pre-push" || active_passthroughs.contains(&name) {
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

    Ok(shim_dir)
}

/// Materializes the untracked Waylode `pre-push` collision-gate shim directory
/// under `<git-common-dir>/waylode-hooks` without modifying tracked repository
/// hook files. Returns the path of the generated `pre-push` shim script.
pub fn install_pre_push_hook(
    repo_root: &Path,
    hook_binary: Option<&Path>,
) -> Result<PathBuf, String> {
    let shim_dir = materialize_hooks_shim_dir(repo_root, hook_binary)?;
    Ok(shim_dir.join("pre-push"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use crate::test_support::{git_in, git_repo};

    #[cfg(unix)]
    #[test]
    fn clean_repo_passes_pre_push_collision_check() {
        let repo = git_repo();
        let report = check_collisions(repo.path(), None, DEFAULT_PRE_PUSH_BUDGET);
        assert!(report.ok, "{report:?}");
        assert!(report.clean, "{report:?}");
        assert_eq!(report.exit_code(), 0);
    }

    #[cfg(unix)]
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

    #[cfg(unix)]
    #[test]
    fn install_pre_push_hook_is_idempotent_and_preserves_existing_user_hook() {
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
            first.contains("'/opt/waylode/waylode-hook' pre-push"),
            "{first}"
        );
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

    #[cfg(unix)]
    #[test]
    fn tracked_githooks_stay_clean_and_shim_chains_gate_stdin_args_and_other_hooks() {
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

        let shim_dir = materialize_hooks_shim_dir(root, Some(&failing_hook)).unwrap();
        assert_eq!(shim_dir, shim_hooks_dir(root).unwrap());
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

        let shim_dir = materialize_hooks_shim_dir(root, Some(&passing_hook)).unwrap();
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

    #[cfg(unix)]
    #[test]
    fn resolve_hooks_dir_honors_worktree_and_prevents_self_chaining() {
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

        // Pointing core.hooksPath directly at the shim dir must never self-chain.
        let shim_dir = shim_hooks_dir(root).unwrap();
        git_in(
            root,
            &["config", "core.hooksPath", shim_dir.to_str().unwrap()],
        );
        materialize_hooks_shim_dir(root, Some(Path::new("/opt/waylode/waylode-hook"))).unwrap();
        let shim_content = std::fs::read_to_string(shim_dir.join("pre-push")).unwrap();
        assert!(
            !shim_content.contains("exec \"$orig_hook\""),
            "shim must not self-chain when core.hooksPath already points to shim_dir: {shim_content}"
        );
    }
}
