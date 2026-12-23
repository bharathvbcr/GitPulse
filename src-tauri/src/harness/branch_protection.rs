// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pre-sidecar branch-protection gate for `.waylode/ci.toml` and locked-in branches.
//!
//! Enforces `.waylode/ci.toml` `[land_queue]` branch protection (`protected_branches`
//! and `target_branch_policies`) and locked-in branches (`waylode.lockedBranch`,
//! legacy `gitpulse.lockedBranch`, `archive/`) centrally inside the MANVI command
//! harness before invoking the sidecar, so both desktop IPC mutations
//! (`harness::judge_command_allowing`) and agent Bash hooks
//! (`harness::check_command_in_scope`) produce identical `PolicyStatus::Blocked`
//! verdicts within the hook timeout budget.

use std::path::{Path, PathBuf};

use super::policy::{PolicyStatus, PolicyVerdict};
use super::{
    locate_evaluator, locate_git, scan_shell_tokens, script_of, split_shell_clauses,
    MAX_SCRIPT_DEPTH,
};
use crate::ipc_error::CommandError;

/// Dedicated policy rule identifier for `.waylode/ci.toml` and locked-in branch protection.
pub(crate) const RULE_PROTECTED_BRANCH: &str = "branch.protected";

#[derive(Clone, Copy, PartialEq, Eq)]
enum GateMode {
    /// Desktop IPC command (`judge_command_allowing`): always fails closed on
    /// trust or config errors.
    Ipc,
    /// Agent Bash hook (`check_command_in_scope`): fails closed whenever
    /// `.waylode/ci.toml` is present and invalid or untrusted, while preserving
    /// `HookScope::Untrusted` in untrusted repositories without `.waylode/ci.toml`.
    Hook,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum DestructiveBranchTarget {
    /// Explicit local/remote branch name (stripped of `refs/heads/`).
    Named(String),
    /// Current checked-out branch (`HEAD`), e.g. single-argument `git branch -m <new>`.
    CurrentHead,
}

/// Evaluates an argv-based IPC command (`git branch -d/-D/-m/-M/-f/-C`,
/// `git update-ref -d`, `git push <remote> --delete <branch>` / `:<branch>`)
/// before invoking the MANVI sidecar.
pub(crate) fn gate_argv(
    repo_path: &str,
    argv: &[&str],
    rendered_command: &str,
) -> Option<PolicyVerdict> {
    let repo = Path::new(repo_path);
    if !repo.is_dir() {
        return None;
    }
    let first = *argv.first()?;
    if first != "git" && !first.ends_with("/git") {
        return None;
    }
    let (target_dir, subcmd_start) = parse_git_global_args(repo, &argv[1..]);
    let targets = extract_destructive_branch_targets(&argv[1 + subcmd_start..]);
    if targets.is_empty() {
        return None;
    }
    let effective_repo = find_git_root_fast(&target_dir).unwrap_or(target_dir);
    check_targets(&effective_repo, &targets, rendered_command, GateMode::Ipc)
}

/// Evaluates a shell command string (supporting `git -C`, chained shell clauses,
/// nested `bash -c`/`sh -c`/`eval`, and `refs/heads/` prefixes) before invoking
/// the MANVI sidecar.
pub(crate) fn gate_shell_command(repo_path: &str, command: &str) -> Option<PolicyVerdict> {
    let repo = Path::new(repo_path);
    if !repo.is_dir() {
        return None;
    }
    gate_shell_command_inner(repo, command, command, 0)
}

fn gate_shell_command_inner(
    repo: &Path,
    script: &str,
    original_command: &str,
    depth: usize,
) -> Option<PolicyVerdict> {
    for clause in split_shell_clauses(script) {
        let tokens = scan_shell_tokens(clause);
        if let Some(git_at) = locate_git(&tokens) {
            let mut words: Vec<&str> = Vec::new();
            let mut idx = git_at + 1;
            while idx < tokens.len() {
                if tokens[idx].is_redirect {
                    idx += 2;
                    continue;
                }
                words.push(tokens[idx].text.as_str());
                idx += 1;
            }
            let (target_dir, subcmd_start) = parse_git_global_args(repo, &words);
            let targets = extract_destructive_branch_targets(&words[subcmd_start..]);
            if !targets.is_empty() {
                if let Some(effective_repo) = find_git_root_fast(&target_dir) {
                    if let Some(verdict) =
                        check_targets(&effective_repo, &targets, original_command, GateMode::Hook)
                    {
                        return Some(verdict);
                    }
                }
            }
        }
        if depth < MAX_SCRIPT_DEPTH {
            if let Some((eval_at, kind)) = locate_evaluator(&tokens) {
                if let Some(inner_script) = script_of(&tokens, eval_at, kind) {
                    if let Some(verdict) =
                        gate_shell_command_inner(repo, &inner_script, original_command, depth + 1)
                    {
                        return Some(verdict);
                    }
                }
            }
        }
    }
    None
}

/// Walks git global options (`-C`, `-c`, `--git-dir`, etc.) preceding the
/// subcommand, returning the resolved target directory and the index of the
/// subcommand within `args`.
fn parse_git_global_args(base_repo: &Path, args: &[&str]) -> (PathBuf, usize) {
    let mut target_dir = base_repo.to_path_buf();
    let mut i = 0usize;
    while i < args.len() {
        let arg = args[i];
        if arg == "--" || arg == "-" || !arg.starts_with('-') {
            break;
        }
        match arg {
            "-C" => {
                if let Some(dir) = args.get(i + 1) {
                    apply_dash_c(&mut target_dir, dir);
                    i += 2;
                } else {
                    i += 1;
                }
            }
            opt if opt.starts_with("-C") && opt.len() > 2 => {
                apply_dash_c(&mut target_dir, &opt[2..]);
                i += 1;
            }
            "-c" | "--config-env" | "--git-dir" | "--work-tree" | "--namespace"
            | "--super-prefix" | "--attr-source" => {
                i += if i + 1 < args.len() { 2 } else { 1 };
            }
            _ => {
                i += 1;
            }
        }
    }
    (target_dir, i)
}

fn apply_dash_c(target_dir: &mut PathBuf, dir: &str) {
    let p = Path::new(dir);
    if p.is_absolute() {
        *target_dir = p.to_path_buf();
    } else {
        *target_dir = target_dir.join(p);
    }
}

/// Pure filesystem walk to locate the repository or worktree root containing
/// `start` without spawning `git`.
fn find_git_root_fast(start: &Path) -> Option<PathBuf> {
    let mut cur = if start.is_dir() {
        start.to_path_buf()
    } else {
        return None;
    };
    loop {
        if cur.join(".git").exists() {
            return Some(cur);
        }
        if !cur.pop() {
            return None;
        }
    }
}

/// Extracts destructive branch mutation targets from tokens starting at the git
/// subcommand (e.g. `["branch", "-D", "release/1.0"]`).
///
/// Read-only commands (`git branch`, `git branch -a`, `git branch --list`,
/// `git status`, `git log`, etc.) return an empty vector.
fn extract_destructive_branch_targets(subcmd_args: &[&str]) -> Vec<DestructiveBranchTarget> {
    let Some((&subcmd, rest)) = subcmd_args.split_first() else {
        return Vec::new();
    };
    match subcmd {
        "branch" => extract_branch_subcmd_targets(rest),
        "update-ref" => extract_update_ref_targets(rest),
        "push" => extract_push_delete_targets(rest),
        _ => Vec::new(),
    }
}

fn normalize_branch_arg(raw: &str) -> &str {
    raw.strip_prefix("refs/heads/").unwrap_or(raw)
}

fn extract_branch_subcmd_targets(args: &[&str]) -> Vec<DestructiveBranchTarget> {
    let mut delete = false;
    let mut move_op = false;
    let mut copy_op = false;
    let mut force = false;
    let mut read_only = false;
    let mut positionals: Vec<&str> = Vec::new();
    let mut options_done = false;
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i];
        if !options_done {
            if arg == "--" {
                options_done = true;
                i += 1;
                continue;
            }
            if arg.starts_with("--") {
                let flag_name = arg.split('=').next().unwrap_or(arg);
                match flag_name {
                    "--delete" => delete = true,
                    "--move" => move_op = true,
                    "--copy" => copy_op = true,
                    "--force" => force = true,
                    "--list" | "--show-current" | "--contains" | "--no-contains" | "--merged"
                    | "--no-merged" | "--points-at" | "--edit-description" => {
                        read_only = true;
                    }
                    _ => {}
                }
                if !arg.contains('=')
                    && matches!(
                        flag_name,
                        "--format"
                            | "--sort"
                            | "--points-at"
                            | "--contains"
                            | "--no-contains"
                            | "--merged"
                            | "--no-merged"
                            | "--set-upstream-to"
                    )
                {
                    i += 2;
                    continue;
                }
                i += 1;
                continue;
            }
            if arg.starts_with('-') && arg.len() > 1 {
                let short = &arg[1..];
                if short == "u" {
                    i += 2;
                    continue;
                }
                for ch in short.chars() {
                    match ch {
                        'd' => delete = true,
                        'D' => {
                            delete = true;
                            force = true;
                        }
                        'm' => move_op = true,
                        'M' => {
                            move_op = true;
                            force = true;
                        }
                        'c' => copy_op = true,
                        'C' => {
                            copy_op = true;
                            force = true;
                        }
                        'f' => force = true,
                        _ => {}
                    }
                }
                i += 1;
                continue;
            }
        }
        positionals.push(arg);
        i += 1;
    }

    let mut targets = Vec::new();
    if delete {
        for p in positionals {
            let norm = normalize_branch_arg(p);
            if !norm.is_empty() {
                targets.push(DestructiveBranchTarget::Named(norm.to_string()));
            }
        }
    } else if move_op {
        match positionals.as_slice() {
            [old, new, ..] => {
                let old_norm = normalize_branch_arg(old);
                if !old_norm.is_empty() {
                    targets.push(DestructiveBranchTarget::Named(old_norm.to_string()));
                }
                if force {
                    let new_norm = normalize_branch_arg(new);
                    if !new_norm.is_empty() && new_norm != old_norm {
                        targets.push(DestructiveBranchTarget::Named(new_norm.to_string()));
                    }
                }
            }
            [only] => {
                targets.push(DestructiveBranchTarget::CurrentHead);
                if force {
                    let norm = normalize_branch_arg(only);
                    if !norm.is_empty() {
                        targets.push(DestructiveBranchTarget::Named(norm.to_string()));
                    }
                }
            }
            [] => {}
        }
    } else if copy_op && force {
        match positionals.as_slice() {
            [_, dst, ..] | [dst] => {
                let norm = normalize_branch_arg(dst);
                if !norm.is_empty() {
                    targets.push(DestructiveBranchTarget::Named(norm.to_string()));
                }
            }
            [] => {}
        }
    } else if force && !read_only {
        if let Some(branch) = positionals.first() {
            let norm = normalize_branch_arg(branch);
            if !norm.is_empty() {
                targets.push(DestructiveBranchTarget::Named(norm.to_string()));
            }
        }
    }
    targets
}

fn extract_update_ref_targets(args: &[&str]) -> Vec<DestructiveBranchTarget> {
    let mut delete = false;
    let mut positionals: Vec<&str> = Vec::new();
    let mut options_done = false;
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i];
        if !options_done {
            if arg == "--" {
                options_done = true;
                i += 1;
                continue;
            }
            if arg == "-m" {
                i += 2;
                continue;
            }
            if arg == "-d" {
                delete = true;
                i += 1;
                continue;
            }
            if arg.starts_with('-') {
                i += 1;
                continue;
            }
        }
        positionals.push(arg);
        i += 1;
    }

    if !delete {
        return Vec::new();
    }
    let Some(ref_arg) = positionals.first() else {
        return Vec::new();
    };
    if let Some(branch) = ref_arg.strip_prefix("refs/heads/") {
        if !branch.is_empty() {
            return vec![DestructiveBranchTarget::Named(branch.to_string())];
        }
    }
    Vec::new()
}

fn extract_push_delete_targets(args: &[&str]) -> Vec<DestructiveBranchTarget> {
    let mut delete = false;
    let mut positionals: Vec<&str> = Vec::new();
    let mut options_done = false;
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i];
        if !options_done {
            if arg == "--" {
                options_done = true;
                i += 1;
                continue;
            }
            if matches!(
                arg,
                "-o" | "--push-option" | "--repo" | "--receive-pack" | "--exec"
            ) {
                i += 2;
                continue;
            }
            if arg == "-d" || arg == "--delete" {
                delete = true;
                i += 1;
                continue;
            }
            if arg.starts_with('-') {
                i += 1;
                continue;
            }
        }
        positionals.push(arg);
        i += 1;
    }

    if positionals.len() < 2 {
        return Vec::new();
    }
    let mut targets = Vec::new();
    for spec in &positionals[1..] {
        let raw = if delete {
            *spec
        } else if let Some(rest) = spec.strip_prefix(':') {
            rest
        } else {
            continue;
        };
        if raw.starts_with("refs/") && !raw.starts_with("refs/heads/") {
            continue;
        }
        let norm = normalize_branch_arg(raw);
        if !norm.is_empty() {
            targets.push(DestructiveBranchTarget::Named(norm.to_string()));
        }
    }
    targets
}

/// Reads the current branch name from `.git/HEAD` (or linked worktree gitdir)
/// without spawning `git`. Returns `None` on detached HEAD or unreadable HEAD.
fn read_head_branch_fast(repo: &Path) -> Option<String> {
    let dot_git = repo.join(".git");
    let head_path = if dot_git.is_dir() {
        dot_git.join("HEAD")
    } else if dot_git.is_file() {
        let content = std::fs::read_to_string(&dot_git).ok()?;
        let gitdir = content
            .lines()
            .find_map(|line| line.strip_prefix("gitdir:"))?
            .trim();
        let p = Path::new(gitdir);
        let resolved = if p.is_absolute() {
            p.to_path_buf()
        } else {
            repo.join(p)
        };
        resolved.join("HEAD")
    } else {
        return None;
    };
    let head = std::fs::read_to_string(head_path).ok()?;
    let trimmed = head.trim();
    trimmed
        .strip_prefix("ref: refs/heads/")
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Why a branch may not be deleted, renamed or moved, and how to change that.
pub(crate) struct BranchHold {
    pub(crate) reason: String,
    detail_code: &'static str,
    /// Only the locked-branch configuration could not be read, because the
    /// repository is not trusted.
    locks_untrusted: bool,
}

/// What holds `branch` in `repo`: `.waylode/ci.toml`, a locked-in entry, or
/// protection that could not be read. `None` when it may go.
pub(crate) fn branch_hold(repo: &Path, branch: &str) -> Option<BranchHold> {
    let held = |reason, detail_code| {
        Some(BranchHold {
            reason,
            detail_code,
            locks_untrusted: false,
        })
    };
    match crate::engine::land_queue::ci_toml_protected_branch_reason(repo, branch) {
        Ok(Some(reason)) => return held(protected_words(&reason), "protected_branch"),
        Ok(None) => {}
        Err(err) => return held(unreadable_ci_words(&err), "protected_branch_config_error"),
    }
    match crate::engine::worktree::check_branch_locked_in(repo, branch) {
        Ok(Some(_)) => held(locked_words(branch), "protected_branch"),
        Ok(None) => None,
        Err(err) => Some(BranchHold {
            reason: format!(
                "failing closed because locked-in branch config could not be read ({})",
                err.message()
            ),
            detail_code: "protected_branch_config_error",
            locks_untrusted: crate::repository_trust::refused(err.message()),
        }),
    }
}

/// Asked before a clean-up removes a lane's worktree: why the lane stays whole,
/// or `None` when its branch may be deleted too. Without this the worktree was
/// gone by the time the branch delete was refused.
///
/// `repo_path` is the path the clean-up hands the gate, so both read the same
/// checkout's protection.
pub(crate) fn lane_hold(repo_path: &Path, branch: &str) -> Option<String> {
    let root = find_git_root_fast(repo_path).unwrap_or_else(|| repo_path.to_path_buf());
    branch_hold(&root, branch).map(|hold| {
        format!(
            "the worktree and branch {branch} were kept: {}",
            hold.reason
        )
    })
}

/// `reason` names the `.waylode/ci.toml` entry that protects the branch.
pub(crate) fn protected_words(reason: &str) -> String {
    format!("it is {reason}. To allow this, change that entry first")
}

pub(crate) fn unreadable_ci_words(err: &CommandError) -> String {
    let way_out = if crate::repository_trust::refused(err.message()) {
        "Trusting the repository is enough"
    } else {
        "Correcting that file is enough"
    };
    format!(
        "failing closed because .waylode/ci.toml is untrusted or invalid ({}). {way_out}",
        err.message()
    )
}

pub(crate) fn locked_words(branch: &str) -> String {
    if branch == "archive" || branch.starts_with("archive/") {
        return "it is locked-in: Waylode always keeps archive/ branches, and no setting changes \
                that"
            .to_string();
    }
    format!(
        "it is locked-in by {} (or the older gitpulse.lockedBranch) in the repository's git \
         config. To allow this, remove that entry first; `git config --get-regexp lockedbranch` \
         lists them",
        crate::engine::deadbranch::LOCKED_BRANCH_CONFIG_KEY
    )
}

fn check_targets(
    repo: &Path,
    targets: &[DestructiveBranchTarget],
    command: &str,
    mode: GateMode,
) -> Option<PolicyVerdict> {
    for target in targets {
        let head: String;
        let branch: &str = match target {
            DestructiveBranchTarget::Named(name) => name.as_str(),
            DestructiveBranchTarget::CurrentHead => {
                // Fail closed on invalid/untrusted .waylode/ci.toml even if HEAD
                // cannot be resolved.
                if let Err(err) = crate::ci_local::load_declarative_ci_config(repo) {
                    return Some(blocked_verdict(
                        command,
                        format!(
                            "Refusing destructive branch command on current branch: {}",
                            unreadable_ci_words(&err)
                        ),
                        "protected_branch_config_error",
                    ));
                }
                let Some(current) = read_head_branch_fast(repo) else {
                    continue;
                };
                head = current;
                head.as_str()
            }
        };
        let Some(hold) = branch_hold(repo, branch) else {
            continue;
        };
        // In untrusted repositories without `.waylode/ci.toml`, preserve
        // `HookScope::Untrusted` behavior for agent hooks rather than failing
        // closed on `git config` trust.
        if mode == GateMode::Hook && hold.locks_untrusted {
            continue;
        }
        return Some(blocked_verdict(
            command,
            format!(
                "Refusing destructive branch command targeting `{branch}`: {}",
                hold.reason
            ),
            hold.detail_code,
        ));
    }
    None
}

fn blocked_verdict(target: &str, reason: String, detail_code: &str) -> PolicyVerdict {
    PolicyVerdict {
        status: PolicyStatus::Blocked,
        checked: true,
        target: target.to_string(),
        rule: RULE_PROTECTED_BRANCH.to_string(),
        severity: "hard".to_string(),
        reason,
        demoted: String::new(),
        grant_id: String::new(),
        granted_by: String::new(),
        widened: String::new(),
        degraded: Vec::new(),
        task_id: String::new(),
        detail:
            "GitPulse blocked this destructive branch command before invoking the MANVI sidecar."
                .to_string(),
        detail_code: detail_code.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::git_in;

    fn repo_with_ci_toml(ci_toml: &str) -> tempfile::TempDir {
        let dir = crate::test_support::git_repo();
        let root = dir.path();
        std::fs::write(root.join("README.md"), "seed\n").unwrap();
        git_in(root, &["add", "README.md"]);
        git_in(root, &["commit", "-q", "-m", "initial"]);
        git_in(root, &["branch", "release/1.0"]);
        git_in(root, &["branch", "feat/free"]);
        std::fs::create_dir_all(root.join(".waylode")).unwrap();
        std::fs::write(root.join(".waylode/ci.toml"), ci_toml).unwrap();
        dir
    }

    /// What every clean-up asks before it removes a lane's worktree.
    #[test]
    fn a_lane_is_held_whole_with_the_reason_and_the_way_out() {
        let dir = repo_with_ci_toml("[land_queue]\nprotected_branches = [\"release/*\"]\n");
        let root = dir.path();
        let ci = root.join(".waylode/ci.toml");

        assert_eq!(lane_hold(root, "feat/free"), None, "a valid file, ordinary");
        let held = lane_hold(root, "release/1.0").expect("a protected pattern");
        assert!(held.contains("the worktree and branch release/1.0 were kept"));
        assert!(held.contains(".waylode/ci.toml [land_queue].protected_branches"));
        assert!(held.contains("change that entry first"), "{held}");

        // A value error names no line of its own; the parser adds it.
        std::fs::write(&ci, "[land_queue]\n\nprotected_branches = [\"release/*\n").unwrap();
        let held = lane_hold(root, "feat/free").expect("an unreadable file");
        assert!(held.contains(".waylode/ci.toml"), "{held}");
        assert!(held.contains("line 3"), "{held}");
        assert!(held.contains("Correcting that file is enough"), "{held}");

        std::fs::remove_file(&ci).unwrap();
        assert_eq!(lane_hold(root, "release/1.0"), None, "no file");

        git_in(
            root,
            &[
                "config",
                "--local",
                "--add",
                "gitpulse.lockedBranch",
                "feat",
            ],
        );
        let held = lane_hold(root, "feat/free").expect("a locked branch");
        assert!(held.contains("locked-in"), "{held}");
        assert!(held.contains("remove that entry first"), "{held}");
        let held = lane_hold(root, "archive/old").expect("archive");
        assert!(held.contains("always keeps archive/"), "{held}");
    }

    /// "Could not be opened" is not "is not there".
    #[cfg(unix)]
    #[test]
    fn a_ci_toml_that_cannot_be_opened_is_not_a_missing_one() {
        let dir = repo_with_ci_toml("");
        let root = dir.path();
        let ci = root.join(".waylode/ci.toml");
        std::fs::remove_file(&ci).unwrap();
        std::os::unix::fs::symlink("gone.toml", &ci).unwrap();
        assert!(lane_hold(root, "feat/free").is_some(), "a dangling link");
    }

    #[test]
    fn parser_extracts_destructive_branch_targets_without_read_only_false_positives() {
        assert_eq!(
            extract_destructive_branch_targets(&["branch", "-D", "refs/heads/release/1.0"]),
            vec![DestructiveBranchTarget::Named("release/1.0".into())]
        );
        assert_eq!(
            extract_destructive_branch_targets(&["branch", "-m", "release/1.0", "old-rel"]),
            vec![DestructiveBranchTarget::Named("release/1.0".into())]
        );
        assert_eq!(
            extract_destructive_branch_targets(&["branch", "-m", "new-name"]),
            vec![DestructiveBranchTarget::CurrentHead]
        );
        assert_eq!(
            extract_destructive_branch_targets(&["branch", "-f", "release/1.0", "HEAD~1"]),
            vec![DestructiveBranchTarget::Named("release/1.0".into())]
        );
        assert_eq!(
            extract_destructive_branch_targets(&["update-ref", "-d", "refs/heads/release/1.0"]),
            vec![DestructiveBranchTarget::Named("release/1.0".into())]
        );
        assert_eq!(
            extract_destructive_branch_targets(&["push", "origin", "--delete", "release/1.0"]),
            vec![DestructiveBranchTarget::Named("release/1.0".into())]
        );
        assert_eq!(
            extract_destructive_branch_targets(&["push", "origin", ":refs/heads/release/1.0"]),
            vec![DestructiveBranchTarget::Named("release/1.0".into())]
        );

        // Read-only and non-destructive commands must not match.
        for safe in [
            &["branch"][..],
            &["branch", "-a"][..],
            &["branch", "-vv"][..],
            &["branch", "--list", "release/*"][..],
            &["branch", "--show-current"][..],
            &["branch", "feat/new"][..],
            &["update-ref", "refs/heads/release/1.0", "HEAD"][..],
            &["update-ref", "-d", "refs/tags/v1.0"][..],
            &["push", "origin", "release/1.0"][..],
            &["status"][..],
        ] {
            assert!(
                extract_destructive_branch_targets(safe).is_empty(),
                "expected no destructive target for {safe:?}"
            );
        }
    }

    #[test]
    fn shell_gate_blocks_ci_toml_protected_commands_with_git_c_chains_and_refs_prefix() {
        let dir = repo_with_ci_toml(
            "[land_queue]\nprotected_branches = [\"release/*\"]\n[land_queue.branches]\nmain = \"require_full_suite\"\n",
        );
        let root = dir.path();
        let root_str = root.to_str().unwrap();

        let other = tempfile::tempdir().unwrap();
        let other_str = other.path().to_str().unwrap();

        for cmd in [
            "git branch -D release/1.0",
            "git branch -d refs/heads/release/1.0",
            "git branch -m release/1.0 tmp",
            "git branch -m renamed-main",
            "git branch -f release/1.0 HEAD",
            "git update-ref -d refs/heads/release/1.0",
            "git push origin --delete release/1.0",
            "git push origin :release/1.0",
            "echo ok && git branch -D release/1.0",
            "bash -c 'git branch -D release/1.0'",
        ] {
            let verdict = gate_shell_command(root_str, cmd)
                .unwrap_or_else(|| panic!("expected block for {cmd:?}"));
            assert_eq!(verdict.status, PolicyStatus::Blocked);
            assert!(verdict.checked, "serve_gate requires checked=true");
            assert_eq!(verdict.rule, RULE_PROTECTED_BRANCH);
            assert!(
                verdict.reason.contains(".waylode/ci.toml"),
                "reason should explain .waylode/ci.toml: {}",
                verdict.reason
            );
        }

        // `git -C <repo>` from another directory resolves target repo's `.waylode/ci.toml`.
        let git_c_cmd = format!("git -C {root_str} branch -D release/1.0");
        let verdict =
            gate_shell_command(other_str, &git_c_cmd).expect("git -C must check target repo");
        assert_eq!(verdict.status, PolicyStatus::Blocked);
        assert_eq!(verdict.rule, RULE_PROTECTED_BRANCH);

        // Read-only and unprotected branch commands pass through.
        for allowed in [
            "git branch -a",
            "git branch --list 'release/*'",
            "git branch -D feat/free",
            "echo 'git branch -D release/1.0'",
            "rg 'git branch -D' src/",
        ] {
            assert!(
                gate_shell_command(root_str, allowed).is_none(),
                "unexpected block for {allowed:?}"
            );
        }
    }

    #[test]
    fn gate_blocks_locked_in_branches_and_fails_closed_on_invalid_or_untrusted_ci_toml() {
        let dir = repo_with_ci_toml("[land_queue]\nprotected_branches = [\"release/*\"]\n");
        let root = dir.path();
        let root_str = root.to_str().unwrap();

        // Locked-in branch via git config.
        git_in(root, &["branch", "keep/me"]);
        git_in(
            root,
            &[
                "config",
                "--local",
                "--add",
                crate::engine::deadbranch::LOCKED_BRANCH_CONFIG_KEY,
                "keep/me",
            ],
        );
        let locked_verdict = gate_argv(
            root_str,
            &["git", "branch", "-D", "keep/me"],
            "git branch -D keep/me",
        )
        .expect("locked-in branch must be blocked");
        assert_eq!(locked_verdict.status, PolicyStatus::Blocked);
        assert_eq!(locked_verdict.rule, RULE_PROTECTED_BRANCH);

        // Invalid `.waylode/ci.toml` fails closed even for an ordinary branch.
        std::fs::write(
            root.join(".waylode/ci.toml"),
            "[land_queue]\nunknown_key = \"bad\"\n",
        )
        .unwrap();
        let invalid_verdict = gate_argv(
            root_str,
            &["git", "branch", "-D", "feat/free"],
            "git branch -D feat/free",
        )
        .expect("invalid .waylode/ci.toml must fail closed");
        assert_eq!(invalid_verdict.status, PolicyStatus::Blocked);
        assert_eq!(invalid_verdict.rule, RULE_PROTECTED_BRANCH);
        assert!(invalid_verdict.reason.contains("failing closed"));

        // Untrusted repo WITH `.waylode/ci.toml` fails closed on both IPC and Hook paths.
        std::fs::write(
            root.join(".waylode/ci.toml"),
            "[land_queue]\nprotected_branches = [\"release/*\"]\n",
        )
        .unwrap();
        crate::repository_trust::revoke(root_str).unwrap();
        let untrusted_hook = gate_shell_command(root_str, "git branch -D feat/free")
            .expect("untrusted repo with .waylode/ci.toml must fail closed");
        assert_eq!(untrusted_hook.status, PolicyStatus::Blocked);
        assert_eq!(untrusted_hook.rule, RULE_PROTECTED_BRANCH);

        // Untrusted repo WITHOUT `.waylode/ci.toml` must NOT block ordinary commands or
        // non-archive branch deletes in hook mode (preserves HookScope::Untrusted).
        std::fs::remove_file(root.join(".waylode/ci.toml")).unwrap();
        assert!(gate_shell_command(root_str, "git status").is_none());
        assert!(gate_shell_command(root_str, "git branch -D feat/free").is_none());
        // Archive branches are still blocked without needing git config.
        let archive_verdict = gate_shell_command(root_str, "git branch -D archive/old")
            .expect("archive/* must remain blocked");
        assert_eq!(archive_verdict.status, PolicyStatus::Blocked);
    }
}
