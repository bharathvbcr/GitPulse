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

/// Resolves the directory where Git executes repository hooks for `repo_root`
/// (honoring `core.hooksPath` when configured, else `<git-common-dir>/hooks`).
pub fn resolve_hooks_dir(repo_root: &Path) -> Result<PathBuf, String> {
    if let Ok(out) = git_captured_with_stdin_timeout(
        repo_root,
        &["config", "--local", "--get", "core.hooksPath"],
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

fn managed_pre_push_block(hook_binary: Option<&Path>) -> String {
    let invocation = match hook_binary {
        Some(bin) => {
            let quoted = posix_single_quote(&bin.to_string_lossy());
            format!(
                "if [ -x {quoted} ]; then\n  {quoted} pre-push --repo \"$(git rev-parse --show-toplevel)\"\nelif command -v waylode-hook >/dev/null 2>&1; then\n  waylode-hook pre-push --repo \"$(git rev-parse --show-toplevel)\"\nfi"
            )
        }
        None => "if command -v waylode-hook >/dev/null 2>&1; then\n  waylode-hook pre-push --repo \"$(git rev-parse --show-toplevel)\"\nfi".to_string(),
    };
    format!("{HOOK_MARKER_START}\n{invocation}\n{HOOK_MARKER_END}\n")
}

/// Installs or updates the local Waylode `pre-push` collision gate in
/// `repo_root`'s git hooks directory without clobbering existing user hook
/// logic. Returns the path of the installed `pre-push` hook script.
pub fn install_pre_push_hook(
    repo_root: &Path,
    hook_binary: Option<&Path>,
) -> Result<PathBuf, String> {
    let hooks_dir = resolve_hooks_dir(repo_root)?;
    std::fs::create_dir_all(&hooks_dir).map_err(|e| {
        format!(
            "could not create hooks directory {}: {e}",
            hooks_dir.display()
        )
    })?;
    let hook_path = hooks_dir.join("pre-push");
    let block = managed_pre_push_block(hook_binary);

    let updated = if hook_path.exists() {
        let existing = std::fs::read_to_string(&hook_path)
            .map_err(|e| format!("could not read {}: {e}", hook_path.display()))?;
        if let (Some(start), Some(end)) = (
            existing.find(HOOK_MARKER_START),
            existing.find(HOOK_MARKER_END),
        ) {
            if start <= end {
                let after_end = end + HOOK_MARKER_END.len();
                let tail = existing[after_end..].trim_start_matches('\n');
                let mut rebuilt = String::new();
                rebuilt.push_str(&existing[..start]);
                rebuilt.push_str(&block);
                rebuilt.push_str(tail);
                rebuilt
            } else {
                format!("{existing}\n{block}")
            }
        } else {
            let mut combined = existing;
            if !combined.ends_with('\n') {
                combined.push('\n');
            }
            combined.push('\n');
            combined.push_str(&block);
            combined
        }
    } else {
        format!("#!/usr/bin/env bash\nset -euo pipefail\n\n{block}")
    };

    std::fs::write(&hook_path, updated)
        .map_err(|e| format!("could not write {}: {e}", hook_path.display()))?;

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = std::fs::metadata(&hook_path)
            .map_err(|e| format!("could not stat {}: {e}", hook_path.display()))?
            .permissions();
        perms.set_mode(perms.mode() | 0o755);
        std::fs::set_permissions(&hook_path, perms)
            .map_err(|e| format!("could not chmod {}: {e}", hook_path.display()))?;
    }

    Ok(hook_path)
}

#[cfg(test)]
mod tests {
    use super::*;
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
        std::fs::write(&pre_push_path, "#!/usr/bin/env bash\necho user-hook\n").unwrap();

        let fake_bin = Path::new("/opt/waylode/waylode-hook");
        let installed = install_pre_push_hook(repo.path(), Some(fake_bin)).unwrap();
        assert_eq!(installed, pre_push_path);
        let first = std::fs::read_to_string(&installed).unwrap();
        assert!(first.contains("echo user-hook"), "{first}");
        assert!(first.contains(HOOK_MARKER_START), "{first}");
        assert!(
            first.contains("'/opt/waylode/waylode-hook' pre-push"),
            "{first}"
        );

        // Second install updates in place without duplicating the managed block.
        install_pre_push_hook(repo.path(), Some(fake_bin)).unwrap();
        let second = std::fs::read_to_string(&installed).unwrap();
        assert_eq!(
            second.matches(HOOK_MARKER_START).count(),
            1,
            "managed block must not duplicate: {second}"
        );
    }
}
