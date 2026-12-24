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
    command_position, is_git_program, locate_evaluator, locate_git, scan_shell_tokens, script_of,
    shell_dir, split_shell_clauses, words_of, ShellToken, MAX_SCRIPT_DEPTH,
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
    /// `git push --prune <remote> <src>*:<dst>*`: every branch of the remote
    /// that `dst` covers and that has no local `src`. Both are full refs.
    Pruned {
        remote: String,
        src: String,
        dst: String,
    },
}

/// Git takes any unambiguous start of a long option. `known` lists the
/// destructive ones first, so a start that fits several counts as the worst.
fn long_option(arg: &str, known: &[&'static str]) -> Option<&'static str> {
    let name = arg.split('=').next().unwrap_or(arg);
    known
        .iter()
        .find(|option| **option == name)
        .or_else(|| known.iter().find(|option| option.starts_with(name)))
        .copied()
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
    if !is_git_program(first) {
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
    gate_shell_command_inner(vec![Some(repo.to_path_buf())], command, command, 0)
}

/// The folders a clause may run in: one, unless the line leaves it open whether
/// a `cd` counts for it. `None` is a folder the line does not tell.
type Places = Vec<Option<PathBuf>>;

fn gate_shell_command_inner(
    mut here: Places,
    script: &str,
    original_command: &str,
    depth: usize,
) -> Option<PolicyVerdict> {
    let clauses = split_shell_clauses(script);
    let after = |clause: &str| {
        let end = clause.as_ptr() as usize - script.as_ptr() as usize + clause.len();
        script[end..].trim_start()
    };
    let in_background = |c: &&str| after(c).starts_with('&') && !after(c).starts_with("&&");
    let mut only_moved = !script.contains(['(', ')']) && !clauses.iter().any(in_background);
    let mut git_dir_left_set = false;
    for clause in &clauses {
        let tokens = scan_shell_tokens(clause.trim_start_matches(['(', ' ', '\t']));
        if let Some(moved) = moved_to(&tokens, &here) {
            // A `cd` at the head of the line counts for all of it. In a subshell, a
            // pipe, a block or behind another command it may not: both are judged.
            only_moved &= command_position(&tokens) == 0 && !after(clause).starts_with('|');
            if only_moved {
                here.clear();
            }
            here.extend(moved);
            here.sort_unstable();
            here.dedup();
            if here.len() > 8 {
                here = vec![None];
            }
            continue;
        }
        only_moved = false;
        let git_at = locate_git(&tokens);
        let before = words_of(&tokens[..git_at.unwrap_or(tokens.len())]);
        let git_dir = before.iter().rev().find_map(|w| w.strip_prefix("GIT_DIR="));
        if let Some(git_at) = git_at {
            // Ahead of a `--git-dir` of the command's own, which wins.
            let mut args = git_dir.map_or(Vec::new(), |dir| vec!["--git-dir", dir]);
            args.extend(words_of(&tokens[git_at + 1..]));
            let subcmd_start = parse_git_global_args(Path::new(""), &args).1;
            let targets = extract_destructive_branch_targets(&args[subcmd_start..]);
            for place in here.iter().filter(|_| !targets.is_empty()) {
                let dir = parse_git_global_args(&place.clone().unwrap_or_default(), &args).0;
                let known = !git_dir_left_set && (place.is_some() || dir.is_absolute());
                let refused = check_targets_in(known.then_some(&*dir), &targets, original_command);
                if refused.is_some() {
                    return refused;
                }
            }
        } else {
            // It may hold for what follows (`export GIT_DIR=…`), or not.
            git_dir_left_set |= git_dir.is_some();
        }
        if depth < MAX_SCRIPT_DEPTH {
            if let Some((eval_at, kind)) = locate_evaluator(&tokens) {
                if let Some(inner) = script_of(&tokens, eval_at, kind) {
                    let places = if git_dir_left_set {
                        vec![None]
                    } else {
                        here.clone()
                    };
                    let refused =
                        gate_shell_command_inner(places, &inner, original_command, depth + 1);
                    if refused.is_some() {
                        return refused;
                    }
                }
            }
        }
    }
    None
}

/// Where a `cd`, `pushd` or `popd` leads from each place, or `None` when the
/// clause is none of them.
fn moved_to(tokens: &[ShellToken<'_>], here: &[Option<PathBuf>]) -> Option<Places> {
    let words = words_of(&tokens[command_position(tokens)..]);
    let (&verb, rest) = words.split_first()?;
    if !matches!(verb, "cd" | "pushd" | "popd") {
        return None;
    }
    let dir = rest.iter().find(|w| !matches!(**w, "--" | "-L" | "-P"));
    let told = verb != "popd" && !tokens.iter().any(|tok| tok.expands);
    let dir = dir.filter(|w| told && !w.starts_with(['-', '+']));
    let lead = |place: &Option<PathBuf>| {
        let mut to = place.clone().unwrap_or_default();
        apply_dash_c(&mut to, dir?);
        (place.is_some() || to.is_absolute()).then_some(to)
    };
    Some(here.iter().map(lead).collect())
}

/// [`check_targets`] for the repository git would find from `dir`.
fn check_targets_in(
    dir: Option<&Path>,
    targets: &[DestructiveBranchTarget],
    command: &str,
) -> Option<PolicyVerdict> {
    let found = dir.and_then(|dir| crate::engine::process::canonicalize_plain(dir).ok());
    let Some(found) = found.filter(|dir| dir.is_dir()) else {
        // The shell may still fill the name in (`~`, `$DIR`) or make the folder
        // first, so what is protected there is unknown, not nothing.
        let named = dir.map_or(String::new(), |dir| format!(" ({})", dir.display()));
        return Some(blocked_verdict(
            command,
            format!(
                "Refusing destructive branch command: the folder it would run in{named} could \
                 not be found, so what is protected there could not be read. Write the folder \
                 out in full, without `~` or a variable, and run it again"
            ),
            "protected_branch_config_error",
        ));
    };
    // A bare repository is one itself. Below a `.git` folder the checkout counts.
    let bare = found.join("HEAD").is_file()
        && found.join("objects").is_dir()
        && !found.components().any(|part| part.as_os_str() == ".git");
    let root = if bare {
        Some(found)
    } else {
        find_git_root_fast(&found)
    };
    // Without a repository there git refuses by itself.
    check_targets(&root?, targets, command, GateMode::Hook)
}

/// Walks git global options (`-C`, `-c`, `--git-dir`, etc.) preceding the
/// subcommand, returning the resolved target directory and the index of the
/// subcommand within `args`.
fn parse_git_global_args(base_repo: &Path, args: &[&str]) -> (PathBuf, usize) {
    let mut target_dir = base_repo.to_path_buf();
    // Read from where the last `-C` leads, wherever it stands on the line.
    // `--work-tree` alone does not change which repository the branches are in.
    let mut git_dir = None;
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
                if arg == "--git-dir" {
                    git_dir = args.get(i + 1).copied().or(git_dir);
                }
                i += if i + 1 < args.len() { 2 } else { 1 };
            }
            opt if opt.starts_with("--git-dir=") => {
                git_dir = opt.strip_prefix("--git-dir=");
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }
    if let Some(dir) = git_dir {
        apply_dash_c(&mut target_dir, dir);
    }
    (target_dir, i)
}

fn apply_dash_c(target_dir: &mut PathBuf, dir: &str) {
    let dir = shell_dir(dir, cfg!(windows));
    let p = Path::new(dir.as_ref());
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

/// `refs/HEADS/x` is `refs/heads/x` on a disk that ignores case, and names no
/// branch anywhere else.
fn strip_heads(raw: &str) -> Option<&str> {
    const HEADS: &str = "refs/heads/";
    raw.get(..HEADS.len())
        .filter(|start| start.eq_ignore_ascii_case(HEADS))
        .map(|_| &raw[HEADS.len()..])
}

fn normalize_branch_arg(raw: &str) -> &str {
    strip_heads(raw).unwrap_or(raw)
}

const BRANCH_OPTIONS: &[&str] = &[
    "--delete",
    "--move",
    "--copy",
    "--force",
    "--list",
    "--show-current",
    "--contains",
    "--no-contains",
    "--merged",
    "--no-merged",
    "--points-at",
    "--edit-description",
    "--format",
    "--sort",
    "--set-upstream-to",
    "--forked",
    "--delete-merged",
];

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
                let flag_name = long_option(arg, BRANCH_OPTIONS).unwrap_or("");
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
                            | "--forked"
                            | "--delete-merged"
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
                for (at, ch) in short.char_indices() {
                    match ch {
                        // The rest is the value; with no rest, the next word.
                        'u' => {
                            i += usize::from(at + 1 == short.len());
                            break;
                        }
                        't' => break,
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
        i += 1;
        if options_done || !arg.starts_with('-') || arg.len() < 2 {
            positionals.push(arg);
        } else if arg == "--" {
            options_done = true;
        } else if !arg.starts_with("--") {
            for (at, ch) in arg.char_indices().skip(1) {
                match ch {
                    'd' => delete = true,
                    'm' => {
                        i += usize::from(at + 1 == arg.len());
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    // A new value of all zeros deletes the ref, like `-d`.
    let zero = |value: &&str| value.len() >= 40 && value.bytes().all(|b| b == b'0');
    if !delete && !positionals.get(1).is_some_and(zero) {
        return Vec::new();
    }
    match positionals.first() {
        Some(&"HEAD") => vec![DestructiveBranchTarget::CurrentHead],
        Some(name) => strip_heads(name)
            .filter(|branch| !branch.is_empty())
            .map(|branch| vec![DestructiveBranchTarget::Named(branch.to_string())])
            .unwrap_or_default(),
        None => Vec::new(),
    }
}

const PUSH_OPTIONS: &[&str] = &[
    "--delete",
    "--prune",
    "--no-prune",
    "--all",
    "--branches",
    "--repo",
    "--push-option",
    "--receive-pack",
    "--exec",
    "--recurse-submodules",
];

fn extract_push_delete_targets(args: &[&str]) -> Vec<DestructiveBranchTarget> {
    let mut delete = false;
    let mut prune = false;
    let mut all = false;
    let mut repo_option: Option<&str> = None;
    let mut positionals: Vec<&str> = Vec::new();
    let mut options_done = false;
    let mut i = 0usize;

    while i < args.len() {
        let arg = args[i];
        i += 1;
        if options_done || !arg.starts_with('-') || arg.len() < 2 {
            positionals.push(arg);
        } else if arg == "--" {
            options_done = true;
        } else if arg.starts_with("--") {
            match long_option(arg, PUSH_OPTIONS) {
                Some("--delete") => delete = true,
                Some("--prune") => prune = true,
                Some("--no-prune") => prune = false,
                Some("--all" | "--branches") => all = true,
                Some(option) => {
                    let value = arg.split_once('=').map(|(_, value)| value);
                    let value = value.or_else(|| {
                        i += 1;
                        args.get(i - 1).copied()
                    });
                    if option == "--repo" {
                        repo_option = value;
                    }
                }
                None => {}
            }
        } else {
            for (at, ch) in arg.char_indices().skip(1) {
                match ch {
                    'd' => delete = true,
                    'o' => {
                        i += usize::from(at + 1 == arg.len());
                        break;
                    }
                    _ => {}
                }
            }
        }
    }

    let specs = positionals.get(1..).unwrap_or_default();
    let mut targets = Vec::new();
    for spec in specs {
        let spec = spec.strip_prefix('+').unwrap_or(spec);
        let raw = if delete {
            spec
        } else if let Some(rest) = spec.strip_prefix(':') {
            rest
        } else {
            continue;
        };
        // The remote end is looked up by Git's own rules, which try
        // `refs/<name>` too.
        let short = raw.strip_prefix("heads/");
        for name in [strip_heads(raw).or(short), Some(raw)]
            .into_iter()
            .flatten()
        {
            if !name.is_empty() && !name.starts_with("refs/") {
                targets.push(DestructiveBranchTarget::Named(name.to_string()));
            }
        }
        targets.dedup();
    }
    if prune {
        let remote = positionals.first().copied().or(repo_option);
        let every = all.then_some(":");
        for spec in specs.iter().copied().chain(every) {
            let spec = spec.strip_prefix('+').unwrap_or(spec);
            let (src, dst) = match spec {
                // Every branch both sides have: `refs/heads/*` for a prune.
                ":" => ("refs/heads/*", "refs/heads/*"),
                _ => spec.split_once(':').unwrap_or((spec, spec)),
            };
            if src.contains('*') && dst.contains('*') {
                targets.push(DestructiveBranchTarget::Pruned {
                    remote: remote.unwrap_or("origin").to_string(),
                    src: src.to_string(),
                    dst: dst.to_string(),
                });
            }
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

impl BranchHold {
    fn by(reason: String) -> Self {
        Self {
            reason,
            detail_code: "protected_branch",
            locks_untrusted: false,
        }
    }

    fn ci_unreadable(err: &CommandError) -> Self {
        Self {
            detail_code: "protected_branch_config_error",
            ..Self::by(unreadable_ci_words(err))
        }
    }

    /// A question to Git about `what` went unanswered.
    fn git_unanswered(what: &str, err: &CommandError) -> Self {
        Self {
            reason: format!(
                "failing closed because {what} could not be read ({})",
                err.message()
            ),
            detail_code: "protected_branch_config_error",
            locks_untrusted: crate::repository_trust::refused(err.message()),
        }
    }
}

/// What holds `branch` in `repo`: `.waylode/ci.toml`, a locked-in entry, or
/// protection that could not be read. `None` when it may go.
pub(crate) fn branch_hold(repo: &Path, branch: &str) -> Option<BranchHold> {
    match crate::engine::land_queue::ci_toml_protected_branch_reason(repo, branch) {
        Ok(Some(reason)) => return Some(BranchHold::by(protected_words(&reason))),
        Ok(None) => {}
        Err(err) => return Some(BranchHold::ci_unreadable(&err)),
    }
    match crate::engine::worktree::check_branch_locked_in(repo, branch) {
        Ok(Some(_)) => Some(BranchHold::by(locked_words(branch))),
        Ok(None) => None,
        Err(err) => Some(BranchHold::git_unanswered("locked-in branch config", &err)),
    }
}

/// `name` with `@{-1}`, `@{upstream}` and the like replaced by the local branch
/// they stand for. `None` when they stand for none, which Git refuses itself.
fn spelled_out(repo: &Path, name: &str) -> Result<Option<String>, CommandError> {
    if !name.contains("@{") {
        return Ok(Some(name.to_string()));
    }
    if name.starts_with('-') {
        return Ok(None);
    }
    let run =
        crate::engine::git_cli::git_captured(repo, &["rev-parse", "--symbolic-full-name", name])?;
    if run.incomplete.is_some() {
        return Err("git rev-parse was cut short".into());
    }
    let full = String::from_utf8_lossy(&run.stdout);
    Ok(full
        .trim()
        .strip_prefix("refs/heads/")
        .filter(|_| run.success)
        .map(str::to_string))
}

/// The first protected branch a `git push --prune` may delete: known to be on
/// the remote or written out in the configuration, covered by `dst`, and
/// without the local `src` that would keep it.
fn pruned_hold(
    repo: &Path,
    remote: &str,
    src: &str,
    dst: &str,
) -> Result<Option<(String, BranchHold)>, BranchHold> {
    let ci = crate::engine::land_queue::CiProtection::load(repo)
        .map_err(|err| BranchHold::ci_unreadable(&err))?;
    let unanswered = |err| BranchHold::git_unanswered("the repository's branches", &err);
    let tracking = format!("refs/remotes/{remote}/");
    let listed = crate::engine::git_cli::git_text(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            "refs/heads",
            "refs/remotes",
        ],
    )
    .map_err(unanswered)?;
    let refs: std::collections::HashSet<&str> = listed.lines().collect();
    let locked = crate::engine::deadbranch::locked_in_refs(repo, &[remote.to_string()])
        .map_err(unanswered)?;
    let Some((before, after)) = dst.split_once('*') else {
        return Ok(None);
    };
    let known = refs.iter().filter_map(|name| name.strip_prefix(&tracking));
    let mut names: Vec<&str> = known.chain(ci.plain_names()).collect();
    names.sort_unstable();
    names.dedup();
    for name in names {
        let full = format!("refs/heads/{name}");
        let Some(middle) = full
            .strip_prefix(before)
            .and_then(|rest| rest.strip_suffix(after))
        else {
            continue;
        };
        if refs.contains(src.replacen('*', middle, 1).as_str()) {
            continue;
        }
        let words = if let Some(reason) = ci.reason(name) {
            protected_words(&reason)
        } else if locked.contains(&format!("{tracking}{name}")) {
            locked_words(name)
        } else {
            continue;
        };
        let reason =
            format!("--prune deletes it on {remote} when it has no local branch, and {words}");
        return Ok(Some((name.to_string(), BranchHold::by(reason))));
    }
    Ok(None)
}

/// The branch `target` stands for, in words, and what holds it.
fn held_target(repo: &Path, target: &DestructiveBranchTarget) -> Option<(String, BranchHold)> {
    let quoted = |branch: &str| format!("`{branch}`");
    match target {
        DestructiveBranchTarget::Named(name) => match spelled_out(repo, name) {
            Ok(branch) => {
                let branch = branch?;
                Some((quoted(&branch), branch_hold(repo, &branch)?))
            }
            Err(err) => Some((quoted(name), BranchHold::git_unanswered("that name", &err))),
        },
        DestructiveBranchTarget::CurrentHead => {
            // Fail closed on invalid/untrusted .waylode/ci.toml even if HEAD
            // cannot be resolved.
            if let Err(err) = crate::engine::land_queue::CiProtection::load(repo) {
                return Some(("the current branch".into(), BranchHold::ci_unreadable(&err)));
            }
            let branch = read_head_branch_fast(repo)?;
            Some((quoted(&branch), branch_hold(repo, &branch)?))
        }
        DestructiveBranchTarget::Pruned { remote, src, dst } => {
            match pruned_hold(repo, remote, src, dst) {
                Ok(held) => held.map(|(branch, hold)| (quoted(&branch), hold)),
                Err(hold) => Some((quoted(dst), hold)),
            }
        }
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
    let lower = branch.to_ascii_lowercase();
    if lower == "archive" || lower.starts_with("archive/") {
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
        let Some((branch, hold)) = held_target(repo, target) else {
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
                "Refusing destructive branch command targeting {branch}: {}",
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
    use crate::procguard::LockedSpawn;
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

    /// Neither may hang the caller or fill its memory.
    #[cfg(unix)]
    #[test]
    fn a_ci_toml_that_is_no_ordinary_file_is_refused_at_once() {
        let dir = repo_with_ci_toml("[land_queue]\nprotected_branches = [\"release/*\"]\n");
        let root = dir.path();
        let ci = root.join(".waylode/ci.toml");
        std::fs::rename(&ci, root.join("shared.toml")).unwrap();
        std::os::unix::fs::symlink("../shared.toml", &ci).unwrap();
        assert_eq!(lane_hold(root, "feat/free"), None, "a link to a file");
        assert!(
            lane_hold(root, "release/1.0").is_some(),
            "which still counts"
        );

        std::fs::remove_file(&ci).unwrap();
        std::os::unix::fs::symlink("/dev/zero", &ci).unwrap();
        let held = lane_hold(root, "feat/free").expect("an endless device");
        assert!(held.contains("not a regular file"), "{held}");

        std::fs::remove_file(&ci).unwrap();
        let made = std::process::Command::new("mkfifo")
            .arg(&ci)
            .status_locked();
        assert!(made.unwrap().success());
        let held = lane_hold(root, "feat/free").expect("a pipe nobody writes to");
        assert!(held.contains("not a regular file"), "{held}");

        std::fs::remove_file(&ci).unwrap();
        std::fs::write(&ci, "#".repeat(1024 * 1024 + 1)).unwrap();
        let held = lane_hold(root, "feat/free").expect("a huge file");
        assert!(held.contains("larger than 1024 KiB"), "{held}");
    }

    /// A lane on a commit from before the entry has no such file, or an older
    /// one, and is still bound by the main checkout's.
    #[test]
    fn a_linked_worktree_is_bound_by_the_main_checkouts_file_too() {
        let dir = repo_with_ci_toml("[land_queue]\nprotected_branches = [\"release/*\"]\n");
        let root = dir.path();
        let lanes = tempfile::tempdir().unwrap();
        let lane = lanes.path().join("lane");
        let lane_str = lane.to_str().unwrap();
        git_in(root, &["worktree", "add", "-q", "-b", "lane", lane_str]);
        crate::test_support::trust_repo(&lane);
        assert!(!lane.join(".waylode/ci.toml").exists());

        let blocked = |command: &str| gate_shell_command(lane_str, command).map(|v| v.reason);
        let reason = blocked("git branch -D release/1.0").expect("the main checkout's entry");
        assert!(reason.contains("in the main checkout"), "{reason}");
        assert_eq!(blocked("git branch -D feat/free"), None);

        // Either file protects.
        std::fs::create_dir_all(lane.join(".waylode")).unwrap();
        std::fs::write(
            lane.join(".waylode/ci.toml"),
            "[land_queue]\nprotected_branches = [\"feat/free\"]\n",
        )
        .unwrap();
        assert!(blocked("git branch -D release/1.0").is_some());
        assert!(blocked("git branch -D feat/free").is_some());

        std::fs::remove_file(lane.join(".waylode/ci.toml")).unwrap();
        std::fs::write(root.join(".waylode/ci.toml"), "[land_queue]\nbad = 1\n").unwrap();
        let reason = blocked("git branch -D feat/free").expect("an unreadable main file");
        assert!(reason.contains("in the main checkout"), "{reason}");
    }

    /// Each form is run for real afterwards, so none is here that Git would
    /// not have carried out.
    #[test]
    fn every_spelling_git_accepts_for_deleting_a_protected_branch_is_blocked() {
        let dir = repo_with_ci_toml("[land_queue]\nprotected_branches = [\"rel\"]\n");
        let root = dir.path();
        let root_str = root.to_str().unwrap();
        let remote = tempfile::tempdir().unwrap();
        let remote_str = remote.path().to_str().unwrap();
        git_in(remote.path(), &["init", "-q", "--bare"]);
        git_in(root, &["remote", "add", "far", remote_str]);
        git_in(root, &["branch", "-M", "trunk"]);
        let exists = |at: &Path| {
            std::process::Command::new("git")
                .arg("-C")
                .arg(at)
                .args(["show-ref", "--quiet", "--verify", "refs/heads/rel"])
                .status_locked()
                .unwrap()
                .success()
        };
        let run = |command: &str| {
            let words = scan_shell_tokens(command);
            let words: Vec<&str> = words[1..].iter().map(|t| t.text.as_str()).collect();
            git_in(root, &words);
        };
        let reason = |command: &str| {
            let verdict = gate_shell_command(root_str, command);
            verdict.unwrap_or_else(|| panic!("{command} passed")).reason
        };

        let zero = format!("git update-ref refs/heads/rel {}", "0".repeat(40));
        let zero_head = format!("git update-ref HEAD {}", "0".repeat(40));
        let mut local = vec![
            "git branch --mov rel gone",
            "git branch -fm rel gone",
            "git branch -M --sor refname rel gone",
            "git branch -D @{-1}",
            "git branch -m @{-1} gone",
            "git update-ref -d refs/heads/rel",
            "git update-ref -dm why refs/heads/rel",
            zero.as_str(),
        ];
        if crate::engine::land_queue::branch_names_ignore_case(root) {
            local.push("git branch -D REL");
            local.push("git update-ref -d refs/HEADS/rel");
        }
        for command in local {
            git_in(root, &["branch", "-f", "gone", "trunk"]);
            git_in(root, &["branch", "-D", "gone"]);
            git_in(root, &["branch", "-f", "rel", "trunk"]);
            git_in(root, &["checkout", "-q", "rel"]);
            git_in(root, &["checkout", "-q", "trunk"]);
            assert!(
                reason(command).to_lowercase().contains("`rel`"),
                "{command}"
            );
            run(command);
            assert!(!exists(root), "{command} deletes nothing");
        }
        for command in ["git update-ref -d HEAD", zero_head.as_str()] {
            git_in(root, &["branch", "-f", "rel", "trunk"]);
            git_in(root, &["checkout", "-q", "rel"]);
            assert!(reason(command).contains("`rel`"), "{command}");
            run(command);
            assert!(!exists(root), "{command} deletes nothing");
            git_in(root, &["checkout", "-q", "-f", "trunk"]);
        }

        for command in [
            "git push far +:rel",
            "git push far :heads/rel",
            "git push -fd far rel",
            "git push --del far rel",
            "git push --recurse-submodules no --delete far rel",
            "git push --prune far refs/heads/*:refs/heads/*",
            "git push --prun far +refs/heads/r*",
            "git push --prune far :",
            "git push --prune --all far",
        ] {
            git_in(root, &["branch", "-f", "rel", "trunk"]);
            git_in(root, &["push", "-q", "far", "rel"]);
            git_in(root, &["branch", "-D", "rel"]);
            assert!(reason(command).contains("`rel`"), "{command}");
            run(command);
            assert!(!exists(remote.path()), "{command} deletes nothing");
        }

        // A prune that keeps the branch, and names that stand for others.
        git_in(root, &["branch", "-f", "rel", "trunk"]);
        for allowed in [
            "git push --prune far refs/heads/*:refs/heads/*",
            "git push --prune far refs/tags/*",
            "git push far rel",
            "git update-ref refs/heads/rel HEAD",
            "git branch -D @{-40}",
            "git branch --sort refname",
        ] {
            assert!(gate_shell_command(root_str, allowed).is_none(), "{allowed}");
        }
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

        // `git -C <repo>` from another directory resolves target repo's `.waylode/ci.toml`,
        // however a shell line can write that folder.
        let slashed = root_str.replace('\\', "/");
        let mut spelled = vec![
            super::super::policy::shell_quote(root_str),
            format!("\"{root_str}\""),
            slashed.clone(),
        ];
        if let (true, Some((drive, path))) = (cfg!(windows), slashed.split_once(":/")) {
            spelled.push(format!("/{}/{path}", drive.to_ascii_lowercase()));
            spelled.push(format!("/cygdrive/{drive}/{path}"));
        }
        for folder in spelled {
            let command = format!("git -C {folder} branch -D release/1.0");
            let verdict = gate_shell_command(other_str, &command)
                .unwrap_or_else(|| panic!("git -C must check target repo: {command}"));
            assert_eq!(verdict.status, PolicyStatus::Blocked, "{command}");
            assert_eq!(verdict.rule, RULE_PROTECTED_BRANCH, "{command}");
            assert!(
                verdict.reason.contains("`release/1.0`: it is protected by"),
                "{command}: {}",
                verdict.reason
            );
            let free = format!("git -C {folder} branch -D feat/free");
            assert!(gate_shell_command(other_str, &free).is_none(), "{free}");
        }
        // A bare `C:\repo` loses its backslashes in the shell and names no folder.
        let bare = format!("git -C {root_str} branch -D release/1.0");
        let verdict = gate_shell_command(other_str, &bare).expect("a folder without quotes");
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

    /// Not finding the folder is not finding that nothing is protected in it.
    #[test]
    fn a_folder_that_cannot_be_found_is_not_one_without_protected_branches() {
        let dir = tempfile::tempdir().unwrap();
        let here = dir.path().to_str().unwrap();
        std::fs::create_dir(dir.path().join("plain")).unwrap();
        for folder in [
            "gone",
            "~/gone",
            "\"$LANE\"",
            "plain/../gone",
            "plain -C gone",
        ] {
            for command in [
                format!("git -C {folder} branch -D main"),
                format!("true && git -C {folder} push origin :main"),
                format!("bash -c 'git -C {folder} update-ref -d refs/heads/main'"),
            ] {
                let verdict = gate_shell_command(here, &command)
                    .unwrap_or_else(|| panic!("passed unread: {command}"));
                assert_eq!(verdict.status, PolicyStatus::Blocked, "{command}");
                assert_eq!(verdict.rule, RULE_PROTECTED_BRANCH, "{command}");
                assert_eq!(verdict.detail_code, "protected_branch_config_error");
                assert!(
                    verdict.reason.contains("could not be found"),
                    "{command}: {}",
                    verdict.reason
                );
            }
            // What deletes nothing is no business of this gate.
            for command in ["status", "branch --list", "push origin main"] {
                let command = format!("git -C {folder} {command}");
                assert!(gate_shell_command(here, &command).is_none(), "{command}");
            }
        }
        // A folder that is there and holds no repository: Git refuses that itself.
        assert!(gate_shell_command(here, "git -C plain branch -D main").is_none());
        // A bare one has no checkout around it, and is one all the same.
        let store = dir.path().join("store.git");
        std::fs::create_dir(&store).unwrap();
        git_in(&store, &["init", "-q", "--bare"]);
        assert!(gate_shell_command(here, "git -C store.git branch -D archive/old").is_some());
        assert!(gate_shell_command(here, "git -C store.git branch -D main").is_none());
    }

    #[test]
    fn the_bracket_that_closes_a_subshell_is_in_no_word() {
        for (clause, words) in [
            ("cd plain)", ["cd", "plain"]),
            ("cd 'a b')", ["cd", "a b"]),
            ("cd \"a b\"))", ["cd", "a b"]),
            ("cd a' 'b)", ["cd", "a b"]),
            ("cd 'a b' )", ["cd", "a b"]),
            ("cd 'a (b)')", ["cd", "a (b)"]),
            ("cd 'a b)'", ["cd", "a b)"]),
            ("cd a\\)", ["cd", "a)"]),
            ("cd $(date)", ["cd", "$(date)"]),
        ] {
            assert_eq!(words_of(&scan_shell_tokens(clause)), words, "{clause}");
        }
    }

    /// The `)` that closes a subshell is not part of the word before it,
    /// quoted or not. A Windows path is always quoted, and a folder read as
    /// `C:\\there)` is one that cannot be found.
    #[test]
    fn a_subshells_closing_paren_is_dropped_after_a_quoted_word_too() {
        let words = |clause: &str| -> Vec<String> {
            let tokens = super::super::scan_shell_tokens(clause);
            words_of(&tokens).into_iter().map(str::to_owned).collect()
        };
        assert_eq!(words("cd there)"), ["cd", "there"]);
        assert_eq!(words(r"cd 'C:\a b\there')"), ["cd", r"C:\a b\there"]);
        assert_eq!(words("cd \"/a b/there\")"), ["cd", "/a b/there"]);
        assert_eq!(
            words("git branch -D 'mine'))"),
            ["git", "branch", "-D", "mine"]
        );
        // Quoted or escaped, it is the name's own.
        assert_eq!(
            words("git branch -D 'mine)'"),
            ["git", "branch", "-D", "mine)"]
        );
        assert_eq!(
            words(r"git branch -D mine\)"),
            ["git", "branch", "-D", "mine)"]
        );
        // An even run of backslashes escapes itself and leaves the `)` the
        // subshell's; an odd one escapes it.
        assert_eq!(
            words(r"git branch -D mine\\)"),
            ["git", "branch", "-D", r"mine\"]
        );
        assert_eq!(
            words(r"git branch -D mine\\\)"),
            ["git", "branch", "-D", r"mine\)"]
        );
        assert_eq!(
            words(r"git branch -D mine\\\\))"),
            ["git", "branch", "-D", r"mine\\"]
        );
        assert_eq!(words(r"cd 'C:\there'\\)"), ["cd", r"C:\there\"]);
    }

    #[test]
    fn the_bracket_that_closes_a_subshell_is_in_no_word() {
        for (clause, words) in [
            ("cd plain)", ["cd", "plain"]),
            ("cd 'a b')", ["cd", "a b"]),
            ("cd \"a b\"))", ["cd", "a b"]),
            ("cd a' 'b)", ["cd", "a b"]),
            ("cd 'a b' )", ["cd", "a b"]),
            ("cd 'a (b)')", ["cd", "a (b)"]),
            ("cd 'a b)'", ["cd", "a b)"]),
            ("cd a\\)", ["cd", "a)"]),
            ("cd $(date)", ["cd", "$(date)"]),
        ] {
            assert_eq!(words_of(&scan_shell_tokens(clause)), words, "{clause}");
        }
    }

    /// Each line is run by a real shell afterwards, where there is one, to see
    /// that it deletes the branch the gate judged it for.
    #[test]
    fn a_branch_is_judged_in_the_folder_the_line_moves_to() {
        let here = repo_with_ci_toml("[land_queue]\nprotected_branches = [\"mine\"]\n");
        let there = repo_with_ci_toml("[land_queue]\nprotected_branches = [\"theirs\"]\n");
        let (here, there) = (here.path(), there.path());
        let other = super::super::policy::shell_quote(there.to_str().unwrap());
        let reset = || {
            for repo in [here, there] {
                for branch in ["mine", "theirs"] {
                    git_in(repo, &["branch", "-f", branch, "release/1.0"]);
                }
            }
        };
        let judge = |line: &str| {
            let line = line.replace("{o}", &other);
            let reason = gate_shell_command(here.to_str().unwrap(), &line).map(|v| v.reason);
            (line, reason)
        };
        let run = |line: &str, repo: &Path, branch: &str| {
            reset();
            if cfg!(unix) {
                let status = std::process::Command::new("bash")
                    .args(["-c", line])
                    .current_dir(here)
                    .output_locked()
                    .unwrap();
                let left = crate::test_support::git_stdout(repo, &["branch", "--list", branch]);
                assert_eq!(left.trim(), "", "{line}: {status:?}");
            }
        };

        for line in [
            "cd {o} && git branch -D theirs",
            "cd {o}; git branch -D theirs",
            "cd {o}\ngit branch -D theirs",
            "cd -- {o} >/dev/null && git branch -D theirs",
            "cd {o} && cd . && git branch -D theirs",
            "pushd {o} && git branch -D theirs",
            "true && cd {o} && git branch -D theirs",
            "(cd {o} && git branch -D theirs)",
            "(cd {o}; git branch -D theirs) 2>&1",
            "{ cd {o} && git branch -D theirs; }",
            "if cd {o}; then git branch -D theirs; fi",
            "bash -c \"cd {o} && git branch -D theirs\"",
            "cd {o} && bash -c 'git branch -D theirs'",
            "git --git-dir={o}/.git branch -D theirs",
            "git --git-dir {o}/.git branch -D theirs",
            "GIT_DIR={o}/.git git branch -D theirs",
            "GIT_DIR=\"$PWD/.git\" git --git-dir={o}/.git branch -D theirs",
            "env GIT_DIR={o}/.git git branch -D theirs",
        ] {
            let (line, reason) = judge(line);
            let reason = reason.unwrap_or_else(|| panic!("passed: {line}"));
            assert!(
                reason.contains("`theirs`: it is protected by"),
                "{line}: {reason}"
            );
            run(&line, there, "theirs");
        }
        // The move does not count for the branch: a subshell, a pipe, the
        // background, a command that did not run, a folder left again.
        for line in [
            "(cd {o}); git branch -D mine",
            // Quoted as a Windows path always is, on every platform.
            "(cd \"{o}\"); git branch -D mine",
            "(git branch -D mine)",
            "(git branch -D 'mine')",
            "( (git branch -D \"mine\"))",
            "(cd {o}); git branch -D 'mine'",
            "cd {o} | cat; git branch -D mine",
            "cd {o} && true & git branch -D mine; wait",
            "true || cd {o}; git branch -D mine",
            "bash -c 'cd {o}'; git branch -D mine",
            "git --work-tree={o} branch -D mine",
        ] {
            let (line, reason) = judge(line);
            let reason = reason.unwrap_or_else(|| panic!("passed: {line}"));
            assert!(
                reason.contains("`mine`: it is protected by"),
                "{line}: {reason}"
            );
            run(&line, here, "mine");
        }
        // A folder the line does not tell.
        for line in [
            "cd \"$X\" && git branch -D any",
            "cd ~/x && git branch -D any",
            "cd && git branch -D any",
            "cd - && git push origin :any",
            "cd gone; git branch -D any",
            "popd; git branch -D any",
            "GIT_DIR=\"$X\" git branch -D any",
            "export GIT_DIR={o}/.git; git branch -D any",
            "GIT_DIR={o}/.git bash -c 'git branch -D any'",
            "git --git-dir=\"$X\" branch -D any",
        ] {
            let (line, reason) = judge(line);
            let reason = reason.unwrap_or_else(|| panic!("passed: {line}"));
            assert!(reason.contains("could not be found"), "{line}: {reason}");
        }
        // Known again, or no branch is lost.
        for line in [
            "cd {o} && git branch -D mine",
            "cd \"$X\"; cd {o}; git branch -D mine",
            "git --git-dir={o}/.git branch -D mine",
            "cd {o} && git status",
            "cd \"$X\" && git status",
            "cd \"$X\" && git push origin main",
            "cd src && ls",
            "echo cd {o}; git branch -D theirs",
            "git branch -D theirs",
        ] {
            let (line, reason) = judge(line);
            assert_eq!(reason, None, "{line}");
        }
    }

    #[test]
    fn git_is_judged_under_every_name_it_is_started_by() {
        let dir = repo_with_ci_toml("[land_queue]\nprotected_branches = [\"release/*\"]\n");
        let root = dir.path().to_str().unwrap();
        for program in [
            "git",
            "git.exe",
            "git.cmd",
            "GIT.EXE",
            "Git",
            "/usr/bin/git",
            "/mingw64/bin/git.exe",
            "'C:\\Program Files\\Git\\cmd\\git.exe'",
            "\"C:/Program Files/Git/cmd/git.exe\"",
            "env git.exe",
            "=git",
            "env =/usr/bin/git",
        ] {
            let command = format!("{program} branch -D release/1.0");
            let verdict = gate_shell_command(root, &command)
                .unwrap_or_else(|| panic!("not judged: {command}"));
            assert_eq!(verdict.rule, RULE_PROTECTED_BRANCH, "{command}");
            let free = format!("{program} branch -D feat/free");
            assert!(gate_shell_command(root, &free).is_none(), "{free}");
        }
        for program in ["git.exe", r"C:\Program Files\Git\cmd\git.exe", "GIT"] {
            let argv = |branch| [program, "branch", "-D", branch];
            assert!(gate_argv(root, &argv("release/1.0"), "").is_some());
            assert!(gate_argv(root, &argv("feat/free"), "").is_none());
        }
        // Another program whose name only starts or ends like it.
        for program in ["legit", "gitk", "git-lfs", "git.exe.bak", "digit.exe"] {
            let command = format!("{program} branch -D release/1.0");
            assert!(gate_shell_command(root, &command).is_none(), "{command}");
        }
    }

    #[test]
    fn a_program_name_and_a_closing_bracket_are_read_in_one_line() {
        let dir = repo_with_ci_toml("[land_queue]\nprotected_branches = [\"keep\"]\n");
        let root = dir.path().to_str().unwrap();
        for line in [
            "(=git branch -D 'keep')",
            "( (env =/usr/bin/git branch -D \"keep\"))",
        ] {
            let verdict = gate_shell_command(root, line);
            assert_eq!(
                verdict.map(|v| v.rule).as_deref(),
                Some(RULE_PROTECTED_BRANCH),
                "{line}"
            );
        }
        // Another branch: this bracket is part of its name.
        assert!(gate_shell_command(root, "(=git branch -D 'keep)')").is_none());
    }

    #[test]
    fn a_drive_as_git_bash_and_cygwin_write_it_is_read_on_windows_only() {
        for (written, meant) in [
            ("/c/Users/a/repo", "c:/Users/a/repo"),
            ("/C/repo", "C:/repo"),
            ("/d/", "d:/"),
            ("/d", "d:/"),
            ("/cygdrive/c/repo", "c:/repo"),
            ("/tmp/repo", "/tmp/repo"),
            ("/cd/repo", "/cd/repo"),
            ("//c/share", "//c/share"),
            ("c/repo", "c/repo"),
            ("../c/repo", "../c/repo"),
            ("C:/repo", "C:/repo"),
            ("/1/repo", "/1/repo"),
            ("/", "/"),
            ("", ""),
        ] {
            assert_eq!(shell_dir(written, true), meant, "{written}");
            assert_eq!(shell_dir(written, false), written);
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
