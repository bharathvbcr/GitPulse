// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Cone-mode `git sparse-checkout` inspection and mutation helpers.
//!
//! Operates on the active repository or linked worktree, validates all paths
//! with [`crate::engine::worktree::normalize_sparse_rel_path`], refuses
//! mutating operations when tracked files have uncommitted edits (also those
//! `git status` leaves out), and judges every mutating [`HostCommand`] through
//! the policy gate before execution.

use crate::engine::git_cli::{git_captured, git_text, validate_repo, validate_repo_git_safe};
use crate::engine::git_writer::{config_flag, repo_mutation_lock};
use crate::engine::index_notes::{index_notes, named};
use crate::engine::worktree::normalize_sparse_rel_path;
use crate::harness::{GateArgv, HostCommand, PolicyVerdict};
use crate::ipc_error::CommandError;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

/// Current sparse-checkout configuration and active directory/pattern list for
/// a repository or linked worktree.
///
/// Field-for-field mirror of `SparseCheckoutStatus` in `src/lib/repos/sparseCheckout.ts`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SparseCheckoutStatus {
    /// Whether sparse checkout is enabled (`core.sparseCheckout=true`).
    pub enabled: bool,
    /// Whether cone mode is active (`core.sparseCheckoutCone=true` when enabled).
    pub cone_mode: bool,
    /// Sorted, deduplicated active cone directories (or raw patterns in non-cone mode).
    pub paths: Vec<String>,
}

/// Builds the Git CLI argv for `git sparse-checkout set --cone [-- <paths...>]`.
pub fn set_cone_argv(paths: &[String]) -> HostCommand {
    if paths.is_empty() {
        HostCommand::git(["sparse-checkout", "set", "--cone"])
    } else {
        paths.iter().fold(
            HostCommand::git(["sparse-checkout", "set", "--cone", "--"]),
            |cmd, dir| cmd.path(dir),
        )
    }
}

/// Builds the Git CLI argv for `git sparse-checkout add -- <paths...>`.
pub fn add_argv(paths: &[String]) -> HostCommand {
    paths.iter().fold(
        HostCommand::git(["sparse-checkout", "add", "--"]),
        |cmd, dir| cmd.path(dir),
    )
}

/// Builds the Git CLI argv for `git sparse-checkout disable`.
pub fn disable_argv() -> HostCommand {
    HostCommand::git(["sparse-checkout", "disable"])
}

/// Normalizes, validates, deduplicates, and sorts user-supplied sparse cone paths.
pub fn normalize_sparse_paths(raw_paths: &[String]) -> Result<Vec<String>, CommandError> {
    let mut unique = BTreeSet::new();
    for raw in raw_paths {
        let normalized = normalize_sparse_rel_path(raw)?;
        unique.insert(normalized);
    }
    Ok(unique.into_iter().collect())
}

/// Reads sparse-checkout status for a validated repository or linked worktree.
/// A setting that could not be read is an error and not a full checkout: on that
/// answer `add` would replace patterns it never saw.
pub(crate) fn sparse_checkout_status_in_repo(
    repo: &Path,
) -> Result<SparseCheckoutStatus, CommandError> {
    let enabled = config_flag(repo, "core.sparseCheckout")?.unwrap_or(false);
    if !enabled {
        return Ok(SparseCheckoutStatus {
            enabled: false,
            cone_mode: false,
            paths: Vec::new(),
        });
    }

    // Git defaults `core.sparseCheckoutCone` to true in modern versions when
    // unset, unless explicitly set to false for custom pattern rules.
    let cone_mode = config_flag(repo, "core.sparseCheckoutCone")?.unwrap_or(true);

    let list_run = git_captured(repo, &["sparse-checkout", "list"])?;
    if !list_run.success {
        // Also where a setting Git cannot parse ends up: `config_flag` calls it on.
        return Err(CommandError::plain(format!(
            "Could not read the sparse checkout paths: {}",
            String::from_utf8_lossy(&list_run.stderr).trim()
        )));
    }
    let mut paths = BTreeSet::new();
    for line in String::from_utf8_lossy(&list_run.stdout).lines() {
        let trimmed = line.trim();
        if !trimmed.is_empty() {
            paths.insert(trimmed.to_string());
        }
    }

    Ok(SparseCheckoutStatus {
        enabled: true,
        cone_mode,
        paths: paths.into_iter().collect(),
    })
}

/// Inspects sparse-checkout state for `repo_path` (main checkout or linked worktree).
pub fn sparse_checkout_status(repo_path: &str) -> Result<SparseCheckoutStatus, CommandError> {
    let repo = validate_repo_git_safe(repo_path)?;
    sparse_checkout_status_in_repo(&repo)
}

/// Refuses mutating sparse-checkout operations when tracked files have
/// uncommitted staged, unstaged, or conflicted edits, or edits in files marked
/// assume-unchanged or skip-worktree. `git status` does not show those, and Git
/// deletes an edited skip-worktree file that falls outside the cone.
pub(crate) fn ensure_clean_tracked_tree(repo: &Path) -> Result<(), CommandError> {
    let run = git_captured(repo, &["status", "--porcelain=v1", "-z"])?;
    if !run.success {
        let stderr = String::from_utf8_lossy(&run.stderr).trim().to_string();
        return Err(CommandError::plain(if stderr.is_empty() {
            "Could not verify working-tree cleanliness before updating sparse checkout.".to_string()
        } else {
            format!("Could not verify working-tree cleanliness: {stderr}")
        }));
    }

    let mut fields = run.stdout.split(|&b| b == 0);
    while let Some(entry) = fields.next() {
        if entry.is_empty() {
            continue;
        }
        if entry.len() >= 2 {
            let x = entry[0];
            let y = entry[1];
            // Rename and copy records in `-z` format carry a second NUL-terminated
            // field for the original path; consume it so it is not misread as a status.
            if matches!(x, b'R' | b'C') || matches!(y, b'R' | b'C') {
                let _ = fields.next();
            }
            if (x == b'?' && y == b'?') || (x == b'!' && y == b'!') {
                continue;
            }
        }
        return Err(CommandError::plain(
            "Working tree has uncommitted changes to tracked files. Commit, stash, or discard them before changing sparse checkout.",
        ));
    }

    let notes = index_notes(repo).map_err(|why| {
        CommandError::plain(format!(
            "Could not verify working-tree cleanliness before updating sparse checkout: {why}"
        ))
    })?;
    if !notes.hidden.is_empty() {
        let files: Vec<&str> = notes.hidden.iter().map(String::as_str).collect();
        return Err(CommandError::plain(format!(
            "Git does not show that these files are changed, and changing sparse checkout could delete the changes. They are marked assume-unchanged or skip-worktree: {}. Clear the marks, then commit, stash, or discard the changes.",
            named(&files)
        )));
    }

    Ok(())
}

/// Judges and runs the one `sparse-checkout set` that replaces the cone. `set`
/// turns sparse checkout on by itself, so no `init` runs before it: that would
/// empty the checkout down to the root files before Git has accepted `paths`.
/// A `set` that fails can still have turned it on; `was_enabled` says whether
/// that is undone.
fn set_cone<G>(
    repo: &Path,
    paths: &[String],
    was_enabled: bool,
    gate: &mut G,
) -> Result<PolicyVerdict, CommandError>
where
    G: FnMut(&GateArgv<'_>) -> Result<PolicyVerdict, CommandError>,
{
    let set_cmd = set_cone_argv(paths);
    let policy = gate(&set_cmd.line())?;
    let Err(failed) = git_text(repo, &set_cmd.args()) else {
        return Ok(policy);
    };
    if was_enabled {
        return Err(failed);
    }
    match config_flag(repo, "core.sparseCheckout") {
        Ok(Some(true)) => {}
        Ok(_) => return Err(failed),
        Err(why) => {
            return Err(failed.map_message(|failed| {
                format!(
                    "{failed}\nWhether sparse checkout was turned on could not be read: {}",
                    why.message()
                )
            }))
        }
    }
    let disable_cmd = disable_argv();
    let undone = gate(&disable_cmd.line()).and_then(|_| git_text(repo, &disable_cmd.args()));
    Err(match undone {
        Ok(_) => failed,
        Err(why) => failed.map_message(|failed| {
            format!(
                "{failed}\nSparse checkout was turned on and could not be turned off again: {}",
                why.message()
            )
        }),
    })
}

/// Replaces the active cone-mode sparse-checkout directory list under the
/// repository mutation lock and policy gate.
pub fn sparse_checkout_set_with<G>(
    repo_path: &str,
    paths: &[String],
    mut gate: G,
) -> Result<(PolicyVerdict, SparseCheckoutStatus), CommandError>
where
    G: FnMut(&GateArgv<'_>) -> Result<PolicyVerdict, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    sparse_checkout_set_in_repo(&repo, paths, &mut gate)
}

pub(crate) fn sparse_checkout_set_in_repo<G>(
    repo: &Path,
    paths: &[String],
    gate: &mut G,
) -> Result<(PolicyVerdict, SparseCheckoutStatus), CommandError>
where
    G: FnMut(&GateArgv<'_>) -> Result<PolicyVerdict, CommandError>,
{
    let normalized = normalize_sparse_paths(paths)?;
    let repo_lock = repo_mutation_lock(repo);
    let _guard = repo_lock.lock()?;
    ensure_clean_tracked_tree(repo)?;

    let current = sparse_checkout_status_in_repo(repo)?;
    let policy = set_cone(repo, &normalized, current.enabled, gate)?;

    let status = sparse_checkout_status_in_repo(repo)?;
    Ok((policy, status))
}

/// Convenience wrapper for `sparse_checkout_set_with` when called directly in Rust.
pub fn sparse_checkout_set<G>(
    repo_path: &str,
    paths: &[String],
    gate: G,
) -> Result<(PolicyVerdict, SparseCheckoutStatus), CommandError>
where
    G: FnMut(&GateArgv<'_>) -> Result<PolicyVerdict, CommandError>,
{
    sparse_checkout_set_with(repo_path, paths, gate)
}

/// Adds one or more directories to the active cone-mode sparse checkout under
/// the repository mutation lock and policy gate.
pub fn sparse_checkout_add_with<G>(
    repo_path: &str,
    paths: &[String],
    mut gate: G,
) -> Result<(PolicyVerdict, SparseCheckoutStatus), CommandError>
where
    G: FnMut(&GateArgv<'_>) -> Result<PolicyVerdict, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    sparse_checkout_add_in_repo(&repo, paths, &mut gate)
}

pub(crate) fn sparse_checkout_add_in_repo<G>(
    repo: &Path,
    paths: &[String],
    gate: &mut G,
) -> Result<(PolicyVerdict, SparseCheckoutStatus), CommandError>
where
    G: FnMut(&GateArgv<'_>) -> Result<PolicyVerdict, CommandError>,
{
    let normalized = normalize_sparse_paths(paths)?;
    if normalized.is_empty() {
        return Err(CommandError::plain(
            "Provide at least one repository-relative directory to add to sparse checkout.",
        ));
    }

    let repo_lock = repo_mutation_lock(repo);
    let _guard = repo_lock.lock()?;
    ensure_clean_tracked_tree(repo)?;

    let current = sparse_checkout_status_in_repo(repo)?;
    if current.enabled && !current.cone_mode {
        return Err(CommandError::plain(
            "Repository uses custom non-cone sparse-checkout patterns. Switch to cone mode with Set before adding directories so custom patterns are not lost.",
        ));
    }

    // Git adds only to a sparse checkout that is on. Adding to none is setting one.
    let policy = if current.enabled {
        let add_cmd = add_argv(&normalized);
        let policy = gate(&add_cmd.line())?;
        git_text(repo, &add_cmd.args())?;
        policy
    } else {
        set_cone(repo, &normalized, false, gate)?
    };

    let status = sparse_checkout_status_in_repo(repo)?;
    Ok((policy, status))
}

/// Convenience wrapper for `sparse_checkout_add_with` when called directly in Rust.
pub fn sparse_checkout_add<G>(
    repo_path: &str,
    paths: &[String],
    gate: G,
) -> Result<(PolicyVerdict, SparseCheckoutStatus), CommandError>
where
    G: FnMut(&GateArgv<'_>) -> Result<PolicyVerdict, CommandError>,
{
    sparse_checkout_add_with(repo_path, paths, gate)
}

/// Disables sparse checkout and restores the full working tree under the
/// repository mutation lock and policy gate.
pub fn sparse_checkout_disable_with<G>(
    repo_path: &str,
    mut gate: G,
) -> Result<(PolicyVerdict, SparseCheckoutStatus), CommandError>
where
    G: FnMut(&GateArgv<'_>) -> Result<PolicyVerdict, CommandError>,
{
    let repo = validate_repo(repo_path)?;
    sparse_checkout_disable_in_repo(&repo, &mut gate)
}

pub(crate) fn sparse_checkout_disable_in_repo<G>(
    repo: &Path,
    gate: &mut G,
) -> Result<(PolicyVerdict, SparseCheckoutStatus), CommandError>
where
    G: FnMut(&GateArgv<'_>) -> Result<PolicyVerdict, CommandError>,
{
    let repo_lock = repo_mutation_lock(repo);
    let _guard = repo_lock.lock()?;
    ensure_clean_tracked_tree(repo)?;

    let disable_cmd = disable_argv();
    let policy = gate(&disable_cmd.line())?;
    git_text(repo, &disable_cmd.args())?;

    let status = sparse_checkout_status_in_repo(repo)?;
    Ok((policy, status))
}

/// Convenience wrapper for `sparse_checkout_disable_with` when called directly in Rust.
pub fn sparse_checkout_disable<G>(
    repo_path: &str,
    gate: G,
) -> Result<(PolicyVerdict, SparseCheckoutStatus), CommandError>
where
    G: FnMut(&GateArgv<'_>) -> Result<PolicyVerdict, CommandError>,
{
    sparse_checkout_disable_with(repo_path, gate)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn;
    use std::fs;
    use std::process::Command;

    fn git_in(dir: &Path, args: &[&str]) {
        let mut command = Command::new("git");
        crate::test_support::pin_git(&mut command);
        let out = command
            .args(args)
            .current_dir(dir)
            .env("GIT_AUTHOR_NAME", "Test User")
            .env("GIT_AUTHOR_EMAIL", "test@example.com")
            .env("GIT_COMMITTER_NAME", "Test User")
            .env("GIT_COMMITTER_EMAIL", "test@example.com")
            .output_locked()
            .expect("spawn git");
        assert!(
            out.status.success(),
            "git {:?} failed: {}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    }

    /// The repository is one a person approved, as for every command that changes
    /// a cone: Git keeps the cone in `config.worktree`, which inert admission
    /// does not cover.
    fn init_monorepo(dir: &Path) {
        init_untrusted_monorepo(dir);
        crate::test_support::trust_repo(dir);
    }

    fn init_untrusted_monorepo(dir: &Path) {
        git_in(dir, &["init", "-q", "-b", "main"]);
        fs::create_dir_all(dir.join("apps/web")).unwrap();
        fs::create_dir_all(dir.join("packages/core")).unwrap();
        fs::create_dir_all(dir.join("services/api")).unwrap();
        fs::write(dir.join("README.md"), "# monorepo\n").unwrap();
        fs::write(dir.join("apps/web/index.ts"), "export const web = 1;\n").unwrap();
        fs::write(dir.join("packages/core/lib.ts"), "export const core = 2;\n").unwrap();
        fs::write(dir.join("services/api/main.ts"), "export const api = 3;\n").unwrap();
        git_in(dir, &["add", "."]);
        git_in(dir, &["commit", "-q", "-m", "initial commit"]);
    }

    /// A verdict from a gate that did not run: these tests only record what it was shown.
    fn unjudged() -> PolicyVerdict {
        PolicyVerdict::unchecked(
            "",
            &crate::harness::HarnessError::Unavailable("test gate".into()),
        )
    }

    fn allow_gate(
        seen: &mut Vec<String>,
    ) -> impl FnMut(&GateArgv<'_>) -> Result<PolicyVerdict, CommandError> + '_ {
        move |argv: &GateArgv<'_>| {
            seen.push(argv.full().join(" "));
            Ok(unjudged())
        }
    }

    #[test]
    fn sparse_checkout_lifecycle_status_set_add_disable() {
        let dir = tempfile::TempDir::new().unwrap();
        init_monorepo(dir.path());
        let repo = dir.path().canonicalize().unwrap();

        // Initially full checkout.
        let initial = sparse_checkout_status_in_repo(&repo).unwrap();
        assert_eq!(
            initial,
            SparseCheckoutStatus {
                enabled: false,
                cone_mode: false,
                paths: vec![],
            }
        );

        // Set cone mode to apps/web.
        let mut judged = Vec::new();
        let (_policy, after_set) = sparse_checkout_set_in_repo(
            &repo,
            &["apps/web/".to_string()],
            &mut allow_gate(&mut judged),
        )
        .unwrap();
        assert!(after_set.enabled);
        assert!(after_set.cone_mode);
        assert_eq!(after_set.paths, vec!["apps/web".to_string()]);
        assert!(repo.join("apps/web/index.ts").exists());
        assert!(!repo.join("packages/core/lib.ts").exists());
        assert_eq!(judged, vec!["git sparse-checkout set --cone -- apps/web"]);

        // Add packages/core.
        judged.clear();
        let (_policy, after_add) = sparse_checkout_add_in_repo(
            &repo,
            &["packages/core".to_string()],
            &mut allow_gate(&mut judged),
        )
        .unwrap();
        assert!(after_add.enabled);
        assert!(after_add.cone_mode);
        assert_eq!(
            after_add.paths,
            vec!["apps/web".to_string(), "packages/core".to_string()]
        );
        assert!(repo.join("packages/core/lib.ts").exists());
        assert!(!repo.join("services/api/main.ts").exists());
        assert_eq!(judged, vec!["git sparse-checkout add -- packages/core"]);

        // Disable restores full checkout.
        judged.clear();
        let (_policy, after_disable) =
            sparse_checkout_disable_in_repo(&repo, &mut allow_gate(&mut judged)).unwrap();
        assert!(!after_disable.enabled);
        assert!(!after_disable.cone_mode);
        assert!(after_disable.paths.is_empty());
        assert!(repo.join("services/api/main.ts").exists());
        assert_eq!(judged, vec!["git sparse-checkout disable"]);
    }

    #[test]
    fn the_commands_need_an_approved_repository_and_work_in_one() {
        let dir = tempfile::TempDir::new().unwrap();
        init_untrusted_monorepo(dir.path());
        crate::test_support::name_a_program(dir.path());
        let repo = dir.path().canonicalize().unwrap();
        let path = repo.to_str().unwrap();
        let web = ["apps/web".to_string()];

        let mut judged = Vec::new();
        for refused in [
            sparse_checkout_set_with(path, &web, allow_gate(&mut judged)).map(|_| ()),
            sparse_checkout_add_with(path, &web, allow_gate(&mut judged)).map(|_| ()),
            sparse_checkout_disable_with(path, allow_gate(&mut judged)).map(|_| ()),
            sparse_checkout_status(path).map(|_| ()),
            // Also past the check at the entrance: a setting nobody may read is
            // not "sparse checkout is off".
            sparse_checkout_status_in_repo(&repo).map(|_| ()),
        ] {
            let error = refused.expect_err("nobody approved this repository");
            assert_eq!(
                error.kind(),
                crate::ipc_error::IpcErrorKind::RepositoryTrustRequired,
                "{}",
                error.message()
            );
        }
        assert!(judged.is_empty(), "{judged:?}");

        crate::test_support::trust_repo(&repo);
        let (_, set) = sparse_checkout_set_with(path, &web, allow_gate(&mut judged)).unwrap();
        assert!(set.enabled && set.cone_mode);
        assert_eq!(sparse_checkout_status(path).unwrap(), set);
        assert!(!repo.join("packages/core/lib.ts").exists());
        let (_, off) = sparse_checkout_disable_with(path, allow_gate(&mut judged)).unwrap();
        assert!(!off.enabled);
        assert_full_checkout(&repo);
    }

    #[test]
    fn a_setting_git_cannot_parse_is_an_error_and_not_an_empty_cone() {
        let dir = tempfile::TempDir::new().unwrap();
        init_monorepo(dir.path());
        let repo = dir.path().canonicalize().unwrap();
        git_in(&repo, &["config", "core.sparseCheckout", "perhaps"]);
        sparse_checkout_status_in_repo(&repo).expect_err("nobody knows whether it is on");
    }

    #[test]
    fn rejects_invalid_paths_before_touching_git() {
        let dir = tempfile::TempDir::new().unwrap();
        init_monorepo(dir.path());
        let repo = dir.path().canonicalize().unwrap();

        for bad in [
            "",
            "   ",
            "/etc/passwd",
            "C:/Windows/System32",
            "../outside",
            "apps/../services",
            "-rf",
            "--cone",
            "apps/\0bad",
        ] {
            let mut judged = Vec::new();
            let err = sparse_checkout_set_in_repo(
                &repo,
                &[bad.to_string()],
                &mut allow_gate(&mut judged),
            )
            .expect_err(&format!("expected invalid path {bad:?} to be rejected"));
            assert!(
                judged.is_empty(),
                "invalid path {bad:?} must fail before policy gate; got {judged:?}, err={err:?}"
            );
        }

        // Empty add list is also rejected.
        let mut judged = Vec::new();
        assert!(sparse_checkout_add_in_repo(&repo, &[], &mut allow_gate(&mut judged)).is_err());
        assert!(judged.is_empty());
    }

    #[test]
    fn refuses_mutations_when_tracked_files_are_dirty() {
        let dir = tempfile::TempDir::new().unwrap();
        init_monorepo(dir.path());
        let repo = dir.path().canonicalize().unwrap();

        // Untracked file alone should NOT block sparse checkout.
        fs::write(repo.join("scratch.tmp"), "temp\n").unwrap();
        assert!(ensure_clean_tracked_tree(&repo).is_ok());

        // Modifying a tracked file must refuse set, add, and disable.
        fs::write(repo.join("README.md"), "# dirty\n").unwrap();
        let mut judged = Vec::new();
        let set_err = sparse_checkout_set_in_repo(
            &repo,
            &["apps/web".to_string()],
            &mut allow_gate(&mut judged),
        )
        .expect_err("dirty tree must refuse set");
        assert!(set_err.message().contains("uncommitted changes"));
        assert!(judged.is_empty());

        let add_err = sparse_checkout_add_in_repo(
            &repo,
            &["apps/web".to_string()],
            &mut allow_gate(&mut judged),
        )
        .expect_err("dirty tree must refuse add");
        assert!(add_err.message().contains("uncommitted changes"));

        let disable_err = sparse_checkout_disable_in_repo(&repo, &mut allow_gate(&mut judged))
            .expect_err("dirty tree must refuse disable");
        assert!(disable_err.message().contains("uncommitted changes"));
    }

    #[test]
    fn refuses_mutations_when_a_marked_file_is_changed() {
        for mark in ["skip-worktree", "assume-unchanged"] {
            let dir = tempfile::TempDir::new().unwrap();
            init_monorepo(dir.path());
            let repo = dir.path().canonicalize().unwrap();
            let edited = repo.join("packages/core/lib.ts");
            fs::write(&edited, "export const core = 'my local edit';\n").unwrap();
            git_in(
                &repo,
                &["update-index", &format!("--{mark}"), "packages/core/lib.ts"],
            );

            let mut judged = Vec::new();
            let web = ["apps/web".to_string()];
            let set = sparse_checkout_set_in_repo(&repo, &web, &mut allow_gate(&mut judged));
            let add = sparse_checkout_add_in_repo(&repo, &web, &mut allow_gate(&mut judged));
            let disable = sparse_checkout_disable_in_repo(&repo, &mut allow_gate(&mut judged));
            for outcome in [set, add, disable] {
                let refused = outcome.expect_err("a hidden edit must refuse");
                assert!(
                    refused.message().contains("packages/core/lib.ts"),
                    "{mark}: {}",
                    refused.message()
                );
            }
            assert!(judged.is_empty(), "{mark}: {judged:?}");
            assert_eq!(
                fs::read_to_string(&edited).unwrap(),
                "export const core = 'my local edit';\n"
            );
        }
    }

    #[test]
    fn a_marked_file_without_a_change_does_not_refuse() {
        let dir = tempfile::TempDir::new().unwrap();
        init_monorepo(dir.path());
        let repo = dir.path().canonicalize().unwrap();
        git_in(
            &repo,
            &["update-index", "--skip-worktree", "packages/core/lib.ts"],
        );
        ensure_clean_tracked_tree(&repo).expect("nothing is changed");
    }

    /// Every file of [`init_monorepo`] is on disk and sparse checkout is off.
    fn assert_full_checkout(repo: &Path) {
        for file in [
            "README.md",
            "apps/web/index.ts",
            "packages/core/lib.ts",
            "services/api/main.ts",
        ] {
            assert!(repo.join(file).exists(), "{file} is gone");
        }
        assert!(!sparse_checkout_status_in_repo(repo).unwrap().enabled);
    }

    #[test]
    fn a_path_git_rejects_leaves_the_full_checkout() {
        let dir = tempfile::TempDir::new().unwrap();
        init_monorepo(dir.path());
        let repo = dir.path().canonicalize().unwrap();
        let file = ["apps/web/index.ts".to_string()];

        let mut judged = Vec::new();
        sparse_checkout_set_in_repo(&repo, &file, &mut allow_gate(&mut judged))
            .expect_err("a file is not a cone directory");
        assert_full_checkout(&repo);
        assert_eq!(
            judged,
            vec![
                "git sparse-checkout set --cone -- apps/web/index.ts",
                "git sparse-checkout disable"
            ]
        );

        sparse_checkout_add_in_repo(&repo, &file, &mut allow_gate(&mut judged))
            .expect_err("a file is not a cone directory");
        assert_full_checkout(&repo);
    }

    #[test]
    fn a_gate_that_refuses_the_cone_leaves_the_full_checkout() {
        let dir = tempfile::TempDir::new().unwrap();
        init_monorepo(dir.path());
        let repo = dir.path().canonicalize().unwrap();
        let web = ["apps/web".to_string()];
        let mut gate = |argv: &GateArgv<'_>| {
            let line = argv.full().join(" ");
            if line.contains("sparse-checkout set") || line.contains("sparse-checkout add") {
                return Err(CommandError::plain("refused by policy"));
            }
            Ok(unjudged())
        };

        sparse_checkout_set_in_repo(&repo, &web, &mut gate).expect_err("the gate refuses set");
        assert_full_checkout(&repo);
        sparse_checkout_add_in_repo(&repo, &web, &mut gate).expect_err("the gate refuses add");
        assert_full_checkout(&repo);
    }

    #[test]
    fn adding_to_a_full_checkout_sets_the_cone() {
        let dir = tempfile::TempDir::new().unwrap();
        init_monorepo(dir.path());
        let repo = dir.path().canonicalize().unwrap();
        let mut judged = Vec::new();
        let (_policy, status) = sparse_checkout_add_in_repo(
            &repo,
            &["apps/web".to_string()],
            &mut allow_gate(&mut judged),
        )
        .unwrap();
        assert!(status.enabled && status.cone_mode);
        assert_eq!(status.paths, vec!["apps/web".to_string()]);
        assert!(!repo.join("packages/core/lib.ts").exists());
        assert_eq!(judged, vec!["git sparse-checkout set --cone -- apps/web"]);
    }

    #[test]
    fn reports_non_cone_mode_read_only_and_refuses_add() {
        let dir = tempfile::TempDir::new().unwrap();
        init_monorepo(dir.path());
        let repo = dir.path().canonicalize().unwrap();

        git_in(
            &repo,
            &[
                "sparse-checkout",
                "set",
                "--no-cone",
                "/*.md",
                "/apps/web/*",
            ],
        );
        let status = sparse_checkout_status_in_repo(&repo).unwrap();
        assert!(status.enabled);
        assert!(!status.cone_mode);
        assert!(!status.paths.is_empty());

        let mut judged = Vec::new();
        let err = sparse_checkout_add_in_repo(
            &repo,
            &["packages/core".to_string()],
            &mut allow_gate(&mut judged),
        )
        .expect_err("add in non-cone mode must be refused");
        assert!(err.message().contains("non-cone"));
        assert!(judged.is_empty());
    }
}
