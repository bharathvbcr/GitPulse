//! Pure-Rust policy-guarded worktree mutation wrappers shared by the desktop
//! shell and headless tests.

use serde::{Deserialize, Serialize};

use crate::engine::worktree::{
    self, DevmapMode, DevmapOutcome, MergeTeardownError, MergeTeardownResult, WorktreeCreated,
    WorktreeRemoval,
};
use crate::harness::PolicyVerdict;
use crate::ipc_error::CommandError;
use crate::workbench::WorkbenchState;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Guarded<T> {
    pub policy: PolicyVerdict,
    pub output: T,
}

pub type WorktreeGate<'a> = &'a dyn Fn(&str, &[&str]) -> Result<PolicyVerdict, String>;

#[allow(clippy::too_many_arguments)]
pub fn add_worktree_guarded(
    repo_path: &str,
    target_path: &str,
    new_branch: Option<&str>,
    start_point: Option<&str>,
    detach: bool,
    cow_caches: bool,
    run_hooks: bool,
    devmap: DevmapMode,
    sparse_paths: Option<&[String]>,
    gate: WorktreeGate<'_>,
) -> Result<Guarded<WorktreeCreated>, CommandError> {
    worktree::refuse_gitpulse_lane_target(target_path)?;
    let has_sparse = sparse_paths
        .unwrap_or(&[])
        .iter()
        .any(|s| !s.trim().is_empty());
    let mut policy = None;
    if !has_sparse {
        let argv_owned = worktree::add_worktree_argv_configured(
            target_path,
            new_branch,
            start_point,
            detach,
            false,
        );
        let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
        policy = Some(gate(repo_path, &refs)?);
    }
    let mut judge = |args: &[&str]| -> Result<(), CommandError> {
        let argv: Vec<&str> = std::iter::once("git").chain(args.iter().copied()).collect();
        let verdict = gate(repo_path, &argv)?;
        policy.get_or_insert(verdict);
        Ok(())
    };
    let created = worktree::add_worktree_configured(
        repo_path,
        target_path,
        new_branch,
        start_point,
        detach,
        cow_caches,
        run_hooks,
        devmap,
        sparse_paths,
        &mut judge,
    )?;
    if matches!(
        created.devmap,
        DevmapOutcome::Provisioned { zero_copy: false }
    ) {
        crate::devmap::live::refresh_seeded_worktree(
            &created.path,
            crate::devmap::live::SeededRefresh::Background,
        );
    }
    Ok(Guarded {
        policy: policy.ok_or_else(|| {
            CommandError::plain("The worktree add ran without being judged by the policy gate.")
        })?,
        output: created,
    })
}

pub fn remove_worktree_guarded(
    workbench: &WorkbenchState,
    repo_path: &str,
    target_path: &str,
    force: bool,
    gate: WorktreeGate<'_>,
) -> Result<Guarded<WorktreeRemoval>, CommandError> {
    workbench.refuse_if_in_use(target_path)?;
    let argv_owned = worktree::remove_worktree_argv(target_path, force);
    let refs: Vec<&str> = argv_owned.iter().map(String::as_str).collect();
    let policy = gate(repo_path, &refs)?;
    let output = worktree::remove_worktree(repo_path, target_path, force)?;
    Ok(Guarded { policy, output })
}

#[allow(clippy::too_many_arguments)]
pub fn merge_teardown_guarded(
    workbench: &WorkbenchState,
    repo_path: &str,
    worktree_path: &str,
    target_branch: Option<&str>,
    is_squash: bool,
    expected_tip: Option<&str>,
    require_write_tree: bool,
    task_id: Option<&str>,
    judge: WorktreeGate<'_>,
) -> Result<Guarded<MergeTeardownResult>, MergeTeardownError> {
    workbench.refuse_if_in_use(worktree_path)?;
    let mut policy = None;
    let mut gate = |args: &[&str]| -> Result<(), CommandError> {
        let argv: Vec<&str> = std::iter::once("git").chain(args.iter().copied()).collect();
        let verdict = judge(repo_path, &argv)?;
        policy.get_or_insert(verdict);
        Ok(())
    };
    let result = if require_write_tree {
        let task = task_id.unwrap_or("").to_string();
        let host = workbench.clone();
        let mut verify = move |scratch: &std::path::Path, candidate: &str| {
            crate::workbench::verification_driver::judge_candidate(
                &host,
                &task,
                scratch,
                candidate,
                &mut std::thread::sleep,
            )
        };
        worktree::merge_and_teardown_verified(
            repo_path,
            worktree_path,
            target_branch,
            is_squash,
            expected_tip,
            true,
            Some(&mut verify),
            &mut gate,
        )?
    } else {
        worktree::merge_and_teardown_requiring(
            repo_path,
            worktree_path,
            target_branch,
            is_squash,
            expected_tip,
            false,
            &mut gate,
        )?
    };
    Ok(Guarded {
        policy: policy.ok_or_else(|| {
            MergeTeardownError::from(
                "The merge ran without being judged by the policy gate.".to_string(),
            )
        })?,
        output: result,
    })
}
