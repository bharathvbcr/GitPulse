//! Local Git branch checkout and linked worktree creation for non-GitHub forge requests.
//!
//! Unlike GitHub's `gh pr checkout`, GitLab and Bitbucket requests are checked out using
//! standard `git fetch` against the repository's configured forge remote and `head_ref`.

use super::{configured_self_hosted_gitlab_hosts, pick_forge_remote, ForgeKind};
use crate::engine::git_cli::{git_text, git_text_network, validate_repo};
use crate::engine::git_writer::validate_ref_name;
use crate::engine::worktree::{add_worktree_configured, read_worktree_entries, DevmapMode};
use crate::github::pr_worktree::PrWorktreeOpened;
use crate::ipc_error::CommandError;
use std::path::Path;

fn validate_head_ref(head_ref: &str) -> Result<&str, CommandError> {
    let trimmed = head_ref.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err(CommandError::from("Invalid request branch name"));
    }
    validate_ref_name(trimmed).map_err(CommandError::from)?;
    Ok(trimmed)
}

fn resolve_forge_remote_name(repo: &Path) -> Result<(String, ForgeKind), CommandError> {
    let stdout = git_text(repo, &["remote", "-v"])?;
    let extra_hosts = configured_self_hosted_gitlab_hosts();
    let named = pick_forge_remote(&stdout, &extra_hosts)
        .ok_or_else(|| CommandError::from("No configured Git forge remote found"))?;
    Ok((named.remote_name, named.repo.kind))
}

/// Fetches `head_ref` from the repository's forge remote and checks it out in place.
pub fn checkout_forge_pr(
    repo_path: &str,
    head_ref: &str,
    pr_number: u64,
) -> Result<String, CommandError> {
    if pr_number == 0 {
        return Err(CommandError::from("Invalid request number"));
    }
    let branch = validate_head_ref(head_ref)?;
    let repo = validate_repo(repo_path)?;
    let (remote_name, kind) = resolve_forge_remote_name(&repo)?;
    let tracking_ref = format!("refs/remotes/{remote_name}/{branch}");
    let refspec = format!("refs/heads/{branch}:{tracking_ref}");

    git_text_network(&repo, &["fetch", "--", &remote_name, &refspec])?;

    let local_ref = format!("refs/heads/{branch}");
    let local_exists = git_text(&repo, &["rev-parse", "--verify", "--quiet", &local_ref]).is_ok();

    if local_exists {
        git_text(&repo, &["checkout", "--", branch])?;
        if let Err(err) = git_text(&repo, &["merge", "--ff-only", &tracking_ref]) {
            let prefix = if kind == ForgeKind::GitLab { "!" } else { "#" };
            return Ok(format!(
                "Checked out '{branch}' for {prefix}{pr_number} (could not fast-forward to {remote_name}/{branch}: {}).",
                err.into_message()
            ));
        }
    } else {
        git_text(&repo, &["checkout", "-b", branch, "--track", &tracking_ref])?;
    }

    let prefix = if kind == ForgeKind::GitLab { "!" } else { "#" };
    Ok(format!(
        "Checked out '{branch}' for {} {prefix}{pr_number} in place.",
        kind.pr_noun().to_lowercase()
    ))
}

/// Fetches `head_ref` from the repository's forge remote and opens it in a linked worktree
/// on local branch `pr/{pr_number}` (reusing an existing worktree for that branch if present).
pub fn open_forge_pr_worktree(
    repo_path: &str,
    head_ref: &str,
    pr_number: u64,
    cow_caches: bool,
    run_hooks: bool,
) -> Result<PrWorktreeOpened, CommandError> {
    if pr_number == 0 {
        return Err(CommandError::from("Invalid request number"));
    }
    let branch_head = validate_head_ref(head_ref)?;
    let repo = validate_repo(repo_path)?;
    let (remote_name, _kind) = resolve_forge_remote_name(&repo)?;
    let tracking_ref = format!("refs/remotes/{remote_name}/{branch_head}");
    let refspec = format!("refs/heads/{branch_head}:{tracking_ref}");

    git_text_network(&repo, &["fetch", "--", &remote_name, &refspec])?;
    let head_oid = git_text(&repo, &["rev-parse", &tracking_ref])?
        .trim()
        .to_string();

    let local_branch = format!("pr/{pr_number}");

    let existing_path = read_worktree_entries(&repo).ok().and_then(|entries| {
        entries
            .into_iter()
            .find(|entry| {
                entry.branch.as_deref() == Some(local_branch.as_str()) && !entry.is_prunable
            })
            .map(|entry| entry.path)
    });
    if let Some(existing_path) = existing_path {
        let update_error = git_text(
            Path::new(&existing_path),
            &["merge", "--ff-only", &tracking_ref],
        )
        .err()
        .map(CommandError::into_message);
        return Ok(PrWorktreeOpened {
            path: existing_path,
            branch: local_branch,
            reused: true,
            head_oid,
            cross_repository: false,
            head_ref: branch_head.to_string(),
            head_owner: String::new(),
            created: None,
            update_error,
        });
    }

    let parent = repo
        .parent()
        .ok_or_else(|| CommandError::from("Repository has no parent directory for worktree"))?;
    let repo_name = repo
        .file_name()
        .and_then(|n| n.to_str())
        .filter(|n| !n.is_empty())
        .unwrap_or("repo");
    let target_path = parent.join(format!("{repo_name}.pr-{pr_number}"));
    let target_str = target_path
        .to_str()
        .ok_or_else(|| CommandError::from("Worktree target path is not valid UTF-8"))?
        .to_string();

    let local_ref = format!("refs/heads/{local_branch}");
    let local_exists = git_text(&repo, &["rev-parse", "--verify", "--quiet", &local_ref]).is_ok();
    let (new_branch, start_point) = if local_exists {
        (None, Some(local_branch.as_str()))
    } else {
        (Some(local_branch.as_str()), Some(tracking_ref.as_str()))
    };

    let mut noop_gate = |_argv: &[&str]| -> Result<(), CommandError> { Ok(()) };
    let created = add_worktree_configured(
        repo_path,
        &target_str,
        new_branch,
        start_point,
        false,
        cow_caches,
        run_hooks,
        DevmapMode::None,
        None,
        &mut noop_gate,
    )?;

    let update_error = if local_exists {
        git_text(
            Path::new(&created.path),
            &["merge", "--ff-only", &tracking_ref],
        )
        .err()
        .map(CommandError::into_message)
    } else {
        None
    };

    Ok(PrWorktreeOpened {
        path: created.path.clone(),
        branch: local_branch,
        reused: false,
        head_oid,
        cross_repository: false,
        head_ref: branch_head.to_string(),
        head_owner: String::new(),
        created: Some(created),
        update_error,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_empty_and_option_like_head_refs() {
        assert!(validate_head_ref("").is_err());
        assert!(validate_head_ref("   ").is_err());
        assert!(validate_head_ref("--orphan").is_err());
        assert!(validate_head_ref("feat/idempotency").is_ok());
    }
}
