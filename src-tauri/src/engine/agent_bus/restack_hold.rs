// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The hold Waylode takes on a branch for as long as it rewrites it.
//!
//! Looking for a live agent and then rewriting its branch leaves a gap in which
//! one can start. A hold closes it for every agent that goes through Waylode: it
//! is written under the lock the lane claims are written under, and a claim, a
//! claim transfer and a launch all read it. So an agent was there before the
//! hold, and the check made after it finds the agent, or it comes later and is
//! refused with the reason.
//!
//! Dropping the hold releases it. A hold whose process is gone is nobody's: the
//! next reader ignores it and the next writer removes it.

use super::*;

const HOLDS_FILE: &str = "restack-holds.json";
const HOLDS_CAP_BYTES: u64 = 256 * 1024;

#[derive(Debug, Default, Serialize, Deserialize)]
struct HoldsState {
    #[serde(default)]
    holds: Vec<Hold>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct Hold {
    branch: String,
    worktree: Option<String>,
    pid: u32,
    start_ns: Option<u64>,
    identity: Option<String>,
}

impl Hold {
    /// A process that cannot be asked about still holds.
    fn is_live(&self) -> bool {
        use crate::workbench::process_birth::{recorded_liveness, running_since, stamp, Liveness};
        match self.start_ns {
            Some(start) => !matches!(
                recorded_liveness(self.pid, start, self.identity.as_deref(), &running_since),
                Liveness::Gone
            ),
            None => stamp(self.pid).is_some(),
        }
    }

    fn covers(&self, branch: Option<&str>, worktree: Option<&str>) -> bool {
        branch == Some(self.branch.as_str())
            || matches!((worktree, self.worktree.as_deref()),
                (Some(asked), Some(held)) if same_worktree_path(asked, held))
    }
}

fn read_live(lanes_dir: &Path) -> Result<HoldsState, CommandError> {
    let mut state: HoldsState = read_json_bounded(&lanes_dir.join(HOLDS_FILE), HOLDS_CAP_BYTES)
        .map_err(|error| {
            CommandError::from(format!(
                "{}. It says which branches Waylode is restacking right now, so nothing can be \
                 claimed or restacked until it can be read. When no restack is running, move that \
                 file away; the next restack writes a new one",
                error.message()
            ))
        })?;
    state.holds.retain(Hold::is_live);
    Ok(state)
}

fn write(lanes_dir: &Path, state: &HoldsState) -> Result<(), CommandError> {
    let bytes = serde_json::to_vec_pretty(state)
        .map_err(|e| CommandError::from(format!("cannot serialize restack holds: {e}")))?;
    write_durable_atomic_0600(&lanes_dir.join(HOLDS_FILE), &bytes)
        .map_err(|e| CommandError::from(format!("cannot write the restack hold: {e}")))
}

/// Released when dropped, on every way out of the rewrite.
#[derive(Debug)]
pub(crate) struct RestackHold {
    lanes_dir: PathBuf,
    branch: String,
}

impl Drop for RestackHold {
    fn drop(&mut self) {
        let released = with_bus_lock(&self.lanes_dir, true, || {
            let mut state = read_live(&self.lanes_dir)?;
            state
                .holds
                .retain(|hold| hold.branch != self.branch || hold.pid != std::process::id());
            write(&self.lanes_dir, &state)
        });
        if let Err(error) = released {
            log::warn!(
                target: "restack",
                "the hold on {} could not be released and ends with this process: {}",
                self.branch,
                error.message()
            );
        }
    }
}

/// Holds `branch`, and the worktree it is checked out in, unless an agent has a
/// claim on either. A claim or hold that cannot be read refuses.
pub(crate) fn take(
    repo_path: &str,
    branch: &str,
    worktree: Option<&str>,
) -> Result<RestackHold, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo(repo_path)?;
    with_bus_lock(&lanes_dir, true, || {
        let mut state = read_live(&lanes_dir)?;
        if state.holds.iter().any(|h| h.covers(Some(branch), worktree)) {
            return Err("another restack is already rewriting it".into());
        }
        let claims: ClaimsState = read_json_bounded(&lanes_dir.join(CLAIMS_FILE), 4 * 1024 * 1024)?;
        let peers: PeersState = read_json_bounded(&lanes_dir.join(PEERS_FILE), 4 * 1024 * 1024)?;
        let lanes = filter_live_lanes_with_peers(
            claims.lanes,
            &peers.peers,
            now_epoch_ms(),
            &resolve_live_sessions_for_lanes,
        );
        let claimed = lanes.iter().find(|lane| {
            lane.branch == branch
                || matches!((lane.worktree_path.as_deref(), worktree),
                    (Some(claimed), Some(held)) if same_worktree_path(claimed, held))
        });
        if let Some(lane) = claimed {
            return Err(format!("agent {} holds a claim on it", lane.agent_id).into());
        }
        let pid = std::process::id();
        let stamp = crate::workbench::process_birth::stamp(pid);
        state.holds.push(Hold {
            branch: branch.to_string(),
            worktree: worktree.map(str::to_string),
            pid,
            start_ns: stamp.as_ref().map(|s| s.start_ns),
            identity: stamp.map(|s| s.identity),
        });
        write(&lanes_dir, &state)
    })?;
    Ok(RestackHold {
        lanes_dir,
        branch: branch.to_string(),
    })
}

/// Why nothing may start on `branch` or in `worktree`, if one is held.
fn held(
    lanes_dir: &Path,
    branch: Option<&str>,
    worktree: Option<&str>,
) -> Result<Option<String>, CommandError> {
    let state = read_live(lanes_dir)?;
    let hold = state
        .holds
        .iter()
        .find(|hold| hold.covers(branch, worktree));
    Ok(hold.map(|hold| {
        format!(
            "Waylode is restacking '{}' after its parent landed; try again in a moment",
            hold.branch
        )
    }))
}

/// Refuses while `branch` or `worktree` is held. Call it with the bus lock taken.
pub(super) fn refuse_held(
    lanes_dir: &Path,
    branch: Option<&str>,
    worktree: Option<&str>,
) -> Result<(), CommandError> {
    match held(lanes_dir, branch, worktree)? {
        Some(why) => Err(why.into()),
        None => Ok(()),
    }
}

/// Why a launch must wait, if a hold covers it. Holds that cannot be read say wait
/// too: one of them may be on this branch, and nobody can override what nobody knows.
/// An error is about the repository, not about the holds.
pub(crate) fn launch_held(
    repo_path: &str,
    branch: Option<&str>,
    worktree: Option<&str>,
) -> Result<Option<String>, CommandError> {
    let (_repo, lanes_dir) = lanes_dir_for_repo_git_safe(repo_path)?;
    let held = with_bus_lock(&lanes_dir, false, || held(&lanes_dir, branch, worktree));
    Ok(held.unwrap_or_else(|error| {
        Some(format!(
            "Waylode cannot tell whether it is restacking this branch right now; try again in a \
             moment. {}",
            error.message()
        ))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::procguard::LockedSpawn as _;

    fn claim(repo: &str, agent: &str, branch: &str) -> Result<AgentLaneClaim, CommandError> {
        register_or_update_lane(repo, agent, branch, None, &[], &["src/a.rs".into()], &[])
    }

    fn launch(repo: &str, branch: &str) -> Result<(), String> {
        let preflight = LaunchPreflightRequest {
            repo_path: repo.to_string(),
            checkout_path: None,
            target_branch: Some(branch.to_string()),
            candidate_files: vec!["src/b.rs".into()],
            candidate_symbols: Vec::new(),
            candidate_file_symbols: std::collections::BTreeMap::new(),
            scope_source: PreflightScopeSource::default(),
            exclude_agent_id: None,
            exclude_session_id: None,
            exclude_run_id: None,
            isolate_worktree: false,
        };
        let trusted = crate::repository_trust::TrustedRepoRoot::require(std::path::Path::new(repo))
            .map_err(CommandError::into_message)?;
        crate::preflight_policy::LaunchCoordinator::for_repo(repo)
            .enforce_launch_gate(
                &trusted,
                crate::preflight_policy::LaunchGateRequest {
                    preflight,
                    // Not even a forced launch may start in a branch being rewritten.
                    override_conflicts: true,
                    ..Default::default()
                },
            )
            .map(|_| ())
            .map_err(|refusal| refusal.reason)
    }

    #[test]
    fn a_held_branch_refuses_claims_and_launches_until_it_is_released() {
        let dir = crate::test_support::git_repo();
        crate::test_support::trust_repo(dir.path());
        let repo = dir.path().to_str().unwrap();
        let hold = take(repo, "feat/child", None).unwrap();

        let refused = claim(repo, "claude:one", "feat/child").expect_err("held");
        assert!(refused.message().contains("restacking 'feat/child'"));
        let refused = launch(repo, "feat/child").expect_err("held");
        assert!(refused.contains("restacking 'feat/child'"), "{refused}");
        claim(repo, "claude:two", "feat/other").expect("another branch is free");
        launch(repo, "feat/other").expect("another branch is free");

        drop(hold);
        claim(repo, "claude:one", "feat/child").expect("released");
        let refused = take(repo, "feat/child", None).expect_err("now the agent has it");
        assert!(refused.message().contains("claude:one"), "{refused:?}");
    }

    #[test]
    fn a_panic_releases_the_hold_and_a_dead_process_holds_nothing() {
        let dir = crate::test_support::git_repo();
        crate::test_support::trust_repo(dir.path());
        let repo = dir.path().to_str().unwrap();
        let panicked = std::panic::catch_unwind(|| {
            let _hold = take(repo, "feat/child", None).unwrap();
            panic!("in the middle of the rewrite");
        });
        assert!(panicked.is_err());
        claim(repo, "claude:one", "feat/child").expect("a panic releases the hold");

        let mut gone = std::process::Command::new("true").spawn_locked().unwrap();
        let pid = gone.id();
        gone.wait().unwrap();
        let (_, lanes_dir) = lanes_dir_for_repo(repo).unwrap();
        let hold = Hold {
            branch: "feat/crashed".into(),
            worktree: None,
            pid,
            start_ns: Some(1),
            identity: None,
        };
        write(&lanes_dir, &HoldsState { holds: vec![hold] }).unwrap();
        claim(repo, "claude:two", "feat/crashed").expect("its process is gone");
    }

    /// Whoever can write there can put a file where the folder with the holds was. That
    /// must not read as "nothing is held".
    #[test]
    fn a_file_in_place_of_the_holds_does_not_lift_one() {
        let dir = crate::test_support::git_repo();
        crate::test_support::trust_repo(dir.path());
        let repo = dir.path().to_str().unwrap();
        let hold = take(repo, "feat/child", None).unwrap();
        let (_, lanes_dir) = lanes_dir_for_repo(repo).unwrap();
        let aside = dir.path().join("aside");
        for replaced in [lanes_dir.as_path(), lanes_dir.parent().unwrap()] {
            std::fs::rename(replaced, &aside).unwrap();
            std::fs::write(replaced, b"x").unwrap();
            // `launch` overrides everything that can be overridden.
            let refused = launch(repo, "feat/child").expect_err("the hold still counts");
            assert!(refused.contains("try again"), "{refused}");
            std::fs::remove_file(replaced).unwrap();
            std::fs::rename(&aside, replaced).unwrap();
        }
        let refused = launch(repo, "feat/child").expect_err("held");
        assert!(refused.contains("restacking 'feat/child'"), "{refused}");
        drop(hold);
        launch(repo, "feat/child").expect("released");
    }

    #[test]
    fn holds_that_cannot_be_read_refuse() {
        let dir = crate::test_support::git_repo();
        crate::test_support::trust_repo(dir.path());
        let repo = dir.path().to_str().unwrap();
        drop(take(repo, "feat/child", None).unwrap());
        let (_, lanes_dir) = lanes_dir_for_repo(repo).unwrap();
        std::fs::write(lanes_dir.join(HOLDS_FILE), b"not json").unwrap();
        let store = lanes_dir.join(HOLDS_FILE);
        for refused in [
            take(repo, "feat/child", None).expect_err("unreadable is not free"),
            claim(repo, "claude:one", "feat/child").expect_err("unreadable is not free"),
        ] {
            for told in [store.to_str().unwrap(), "move that file away"] {
                assert!(refused.message().contains(told), "{told}: {refused:?}");
            }
        }
        // `launch` overrides everything that can be overridden.
        let refused = launch(repo, "feat/child").expect_err("unreadable is not free");
        for told in ["try again", store.to_str().unwrap()] {
            assert!(refused.contains(told), "{told}: {refused}");
        }
        // What it says to do works.
        std::fs::remove_file(&store).unwrap();
        launch(repo, "feat/child").unwrap();
        claim(repo, "claude:one", "feat/child").unwrap();
    }
}
