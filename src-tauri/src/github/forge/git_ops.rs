//! Git-native checkout and linked worktree opening for non-GitHub forges
//! (`GitLab` merge requests and `Bitbucket` pull requests).
//!
//! Uses the local repository's configured remote refspecs:
//! - GitLab: fetches `refs/merge-requests/{number}/head` (falling back to
//!   `refs/heads/{head_ref}` when the remote does not advertise merge-request refs).
//! - Bitbucket: fetches `refs/heads/{head_ref}` from the configured remote.
//!
//! Every git mutation is judged through `gate` before execution.

use super::{discover_named_forge_remote, provider_for, ForgeKind, ForgeRepoRef};
use crate::engine::git_cli::{git_text, git_text_network, validate_repo};
use crate::engine::git_writer::validate_ref_name;
use crate::engine::worktree::{
    add_worktree_argv_configured, add_worktree_configured, read_worktree_entries,
    resolve_worktree_path_for_branch, worktree_list_porcelain_argv, DevmapMode,
};
use crate::github::pr_worktree::PrWorktreeOpened;
use crate::ipc_error::CommandError;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

type Gate<'a> = &'a dyn Fn(&str, &[&str]) -> Result<(), String>;

/// Local branch name for a forge PR/MR worktree or checkout (`mr/N` for GitLab, `pr/N` otherwise).
pub fn local_branch_name(kind: ForgeKind, number: u64) -> String {
    match kind {
        ForgeKind::GitLab => format!("mr/{number}"),
        ForgeKind::GitHub | ForgeKind::Bitbucket => format!("pr/{number}"),
    }
}

/// Ordered candidate remote refspecs to fetch for a forge PR/MR.
pub fn remote_fetch_refs(kind: ForgeKind, number: u64, head_ref: &str) -> Vec<String> {
    let mut refs = Vec::new();
    match kind {
        ForgeKind::GitLab => {
            refs.push(format!("refs/merge-requests/{number}/head"));
            if !head_ref.trim().is_empty() {
                refs.push(format!("refs/heads/{}", head_ref.trim()));
            }
        }
        ForgeKind::Bitbucket => {
            if !head_ref.trim().is_empty() {
                refs.push(format!("refs/heads/{}", head_ref.trim()));
            }
        }
        ForgeKind::GitHub => {
            refs.push(format!("refs/pull/{number}/head"));
        }
    }
    refs
}

fn staging_ref(kind: ForgeKind, number: u64) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let prefix = match kind {
        ForgeKind::GitLab => "mr",
        ForgeKind::GitHub | ForgeKind::Bitbucket => "pr",
    };
    format!(
        "refs/gitpulse/{prefix}-heads/{number}-{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    )
}

fn judge(repo_key: &str, argv: &[String], gate: Gate<'_>) -> Result<(), CommandError> {
    let refs: Vec<&str> = argv.iter().map(String::as_str).collect();
    gate(repo_key, &refs).map_err(CommandError::plain)
}

fn fetch_forge_head(
    repo: &Path,
    repo_key: &str,
    remote_name: &str,
    candidates: &[String],
    staging: &str,
    gate: Gate<'_>,
) -> Result<(), CommandError> {
    if remote_name.is_empty() || remote_name.starts_with('-') {
        return Err(CommandError::plain(format!(
            "Remote name {remote_name:?} cannot be fetched safely"
        )));
    }
    if candidates.is_empty() {
        return Err(CommandError::plain(
            "Cannot determine a remote ref to fetch for this pull/merge request",
        ));
    }

    let mut last_err = None;
    for remote_ref in candidates {
        let refspec = format!("+{remote_ref}:{staging}");
        let argv = vec![
            "git".to_string(),
            "fetch".to_string(),
            "--no-tags".to_string(),
            "--".to_string(),
            remote_name.to_string(),
            refspec.clone(),
        ];
        judge(repo_key, &argv, gate)?;
        match git_text_network(repo, &["fetch", "--no-tags", "--", remote_name, &refspec]) {
            Ok(_) => return Ok(()),
            Err(err) => last_err = Some(err),
        }
    }
    Err(last_err.unwrap_or_else(|| CommandError::plain("Failed to fetch remote branch")))
}

fn cleanup_staging(repo: &Path, repo_key: &str, staging: &str, gate: Gate<'_>) {
    let argv = vec![
        "git".to_string(),
        "update-ref".to_string(),
        "-d".to_string(),
        staging.to_string(),
    ];
    if judge(repo_key, &argv, gate).is_ok() {
        let _ = git_text(repo, &["update-ref", "-d", staging]);
    }
}

/// Checks out a GitLab MR or Bitbucket PR in place using local git fetch + switch.
pub fn checkout_forge_pr(
    repo_path: &str,
    forge_repo: &ForgeRepoRef,
    number: u64,
    gate: Gate<'_>,
) -> Result<String, CommandError> {
    if number == 0 {
        return Err(CommandError::plain("Invalid pull/merge request number"));
    }
    let repo = validate_repo(repo_path)?;
    let repo_key = repo
        .to_str()
        .ok_or_else(|| CommandError::plain("Repository path is not valid UTF-8"))?
        .to_string();

    let named = discover_named_forge_remote(repo_path)?.ok_or_else(|| {
        CommandError::plain(format!("No {} remote configured", forge_repo.kind.label()))
    })?;
    let provider = provider_for(forge_repo.kind, Some(repo_path));
    let detail = provider.view_pull_request(forge_repo, number)?;
    let candidates = remote_fetch_refs(forge_repo.kind, number, &detail.head_ref);
    let branch = local_branch_name(forge_repo.kind, number);
    validate_ref_name(&branch)?;

    let staging = staging_ref(forge_repo.kind, number);
    fetch_forge_head(
        &repo,
        &repo_key,
        &named.remote_name,
        &candidates,
        &staging,
        gate,
    )?;

    let checkout_res = (|| -> Result<String, CommandError> {
        let oid = git_text(&repo, &["rev-parse", "--verify", &staging])?
            .trim()
            .to_string();
        let argv = vec![
            "git".to_string(),
            "checkout".to_string(),
            "-B".to_string(),
            branch.clone(),
            oid.clone(),
        ];
        judge(&repo_key, &argv, gate)?;
        git_text(&repo, &["checkout", "-B", &branch, &oid])?;
        Ok(format!(
            "Checked out {} {}{} on branch {branch}",
            forge_repo.kind.pr_noun(),
            forge_repo.kind.pr_prefix(),
            number
        ))
    })();

    cleanup_staging(&repo, &repo_key, &staging, gate);
    checkout_res
}

/// Opens a GitLab MR or Bitbucket PR in a new linked worktree without disturbing
/// the active working tree.
pub fn open_forge_pr_worktree(
    repo_path: &str,
    forge_repo: &ForgeRepoRef,
    number: u64,
    cow_caches: bool,
    run_hooks: bool,
    gate: Gate<'_>,
) -> Result<PrWorktreeOpened, CommandError> {
    if number == 0 {
        return Err(CommandError::plain("Invalid pull/merge request number"));
    }
    let repo = validate_repo(repo_path)?;
    let repo_key = repo
        .to_str()
        .ok_or_else(|| CommandError::plain("Repository path is not valid UTF-8"))?
        .to_string();

    let named = discover_named_forge_remote(repo_path)?.ok_or_else(|| {
        CommandError::plain(format!("No {} remote configured", forge_repo.kind.label()))
    })?;
    let provider = provider_for(forge_repo.kind, Some(repo_path));
    let detail = provider.view_pull_request(forge_repo, number)?;

    let branch = local_branch_name(forge_repo.kind, number);
    validate_ref_name(&branch)?;
    let target_buf = resolve_worktree_path_for_branch(&repo_key, &branch, None)?;
    let target = target_buf
        .to_str()
        .ok_or_else(|| CommandError::plain("Worktree path is not valid UTF-8"))?
        .to_string();

    let list_argv = worktree_list_porcelain_argv();
    judge(&repo_key, &list_argv, gate)?;
    let entries = read_worktree_entries(&repo_key)?;
    if let Some(existing) = entries
        .iter()
        .find(|entry| entry.branch.as_deref() == Some(branch.as_str()))
    {
        let head_oid = git_text(Path::new(&existing.path), &["rev-parse", "HEAD"])
            .map(|s| s.trim().to_string())
            .unwrap_or_else(|_| detail.head_oid.clone());
        return Ok(PrWorktreeOpened {
            path: existing.path.clone(),
            branch,
            reused: true,
            head_oid,
            cross_repository: false,
            head_ref: detail.head_ref,
            head_owner: detail.author,
            created: None,
            update_error: None,
        });
    }

    let candidates = remote_fetch_refs(forge_repo.kind, number, &detail.head_ref);
    let staging = staging_ref(forge_repo.kind, number);
    fetch_forge_head(
        &repo,
        &repo_key,
        &named.remote_name,
        &candidates,
        &staging,
        gate,
    )?;

    let open_res = (|| -> Result<PrWorktreeOpened, CommandError> {
        let oid = git_text(&repo, &["rev-parse", "--verify", &staging])?
            .trim()
            .to_string();
        let branch_ref = format!("refs/heads/{branch}");
        let update_argv = vec![
            "git".to_string(),
            "update-ref".to_string(),
            branch_ref.clone(),
            oid.clone(),
        ];
        judge(&repo_key, &update_argv, gate)?;
        git_text(&repo, &["update-ref", &branch_ref, &oid])?;

        let add_argv = add_worktree_argv_configured(&target, None, Some(&branch), false, false);
        judge(&repo_key, &add_argv, gate)?;

        let mut refuse_sparse = |args: &[&str]| -> Result<(), CommandError> {
            Err(CommandError::plain(format!(
                "pull-request worktrees are full checkouts; refused git {}",
                args.join(" ")
            )))
        };
        let created = add_worktree_configured(
            &repo_key,
            &target,
            None,
            Some(&branch),
            false,
            cow_caches,
            run_hooks,
            DevmapMode::None,
            None,
            &mut refuse_sparse,
        )?;
        Ok(PrWorktreeOpened {
            path: target,
            branch,
            reused: false,
            head_oid: oid,
            cross_repository: false,
            head_ref: detail.head_ref,
            head_owner: detail.author,
            created: Some(created),
            update_error: None,
        })
    })();

    cleanup_staging(&repo, &repo_key, &staging, gate);
    open_res
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builds_forge_specific_branch_names_and_remote_refspecs() {
        assert_eq!(local_branch_name(ForgeKind::GitLab, 42), "mr/42");
        assert_eq!(local_branch_name(ForgeKind::Bitbucket, 12), "pr/12");
        assert_eq!(local_branch_name(ForgeKind::GitHub, 7), "pr/7");

        assert_eq!(
            remote_fetch_refs(ForgeKind::GitLab, 42, "feat/stack"),
            vec![
                "refs/merge-requests/42/head".to_string(),
                "refs/heads/feat/stack".to_string(),
            ]
        );
        assert_eq!(
            remote_fetch_refs(ForgeKind::Bitbucket, 12, "feat/bb"),
            vec!["refs/heads/feat/bb".to_string()]
        );
    }
}
