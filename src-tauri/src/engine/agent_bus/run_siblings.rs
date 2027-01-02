// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The worktrees Waylode made for one race or campaign.
//!
//! A race's candidates change the same files on purpose, and a campaign's next
//! step builds on what an earlier step's worktree still holds. Checked against
//! each other, only the first of them could work. So a check made for one of
//! them leaves out the others, and still counts everybody else's work.
//!
//! Only the host says which run a launch belongs to. It is not part of
//! [`LaunchPreflightRequest`], which callers outside the app fill in.

use super::*;

/// Tells the hooks of an agent Waylode started which run it is one of.
pub const RUN_SIBLINGS_ENV: &str = "WAYLODE_COLLISION_GUARD_RUN";

/// One race or campaign, by its id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RunSiblings {
    Race(String),
    Campaign(String),
}

impl RunSiblings {
    /// The first part of its branches, the folder its worktrees' folder is in,
    /// and its id.
    fn parts(&self) -> (&'static str, &'static str, &str) {
        match self {
            Self::Race(id) => ("race", "races", id),
            Self::Campaign(id) => ("campaign", "campaigns", id),
        }
    }

    /// Whether `worktree`, with `branch` checked out, is one of this run's.
    pub fn holds(&self, worktree: &str, branch: Option<&str>) -> bool {
        let (kind, folder, id) = self.parts();
        if id.is_empty() {
            return false;
        }
        if branch.is_some_and(|branch| branch.starts_with(&format!("{kind}/{id}/"))) {
            return true;
        }
        let names: Vec<&std::ffi::OsStr> = Path::new(worktree)
            .components()
            .map(|part| part.as_os_str())
            .collect();
        names.windows(2).any(|pair| {
            pair[0] == std::ffi::OsStr::new(folder) && pair[1] == std::ffi::OsStr::new(id)
        })
    }

    /// The value of [`RUN_SIBLINGS_ENV`]. Only the app starts such an agent.
    #[cfg(any(feature = "gui", test))]
    pub fn to_env(&self) -> String {
        let (kind, _, id) = self.parts();
        format!("{kind}/{id}")
    }

    /// The run this process's agent is one of. Anything but a value of
    /// [`Self::to_env`] is none, so nothing is left out of a check.
    pub fn from_env() -> Option<Self> {
        Self::parse(&std::env::var(RUN_SIBLINGS_ENV).ok()?)
    }

    fn parse(value: &str) -> Option<Self> {
        match value.split_once('/')? {
            (_, id) if id.is_empty() || id.contains('/') => None,
            ("race", id) => Some(Self::Race(id.to_owned())),
            ("campaign", id) => Some(Self::Campaign(id.to_owned())),
            _ => None,
        }
    }
}

/// Takes the other worktrees of `run` out of a scan made for the launch in
/// `checkout`. That checkout stays, with every conflict it has with work that is
/// not of the run.
fn leave_out(scan: &mut RadarScanInternal, run: &RunSiblings, checkout: &str) {
    let other = |worktree: &str, branch: Option<&str>| {
        run.holds(worktree, branch) && !same_worktree_path(worktree, checkout)
    };
    scan.worktrees
        .retain(|w| !other(&w.path, w.branch.as_deref()));
    scan.layer1_holders.retain(|holder| {
        !other(
            holder.worktree_path.as_deref().unwrap_or_default(),
            Some(&holder.branch),
        )
    });
    scan.overlays
        .retain(|(worktree, branch, _)| !other(worktree, branch.as_deref()));
    scan.report.semantic_conflicts.retain(|pair| {
        !other(&pair.worktree_a, pair.branch_a.as_deref())
            && !other(&pair.worktree_b, pair.branch_b.as_deref())
    });
    scan.report.odb_merge_conflicts.retain(|pair| {
        !other(&pair.worktree_a, pair.branch_a.as_deref())
            && !other(&pair.worktree_b, pair.branch_b.as_deref())
    });
}

/// [`evaluate_launch_preflight`] for a launch that is one of `run`, if any.
pub fn evaluate_launch_preflight_beside(
    req: &LaunchPreflightRequest,
    run: Option<&RunSiblings>,
) -> Result<LaunchPreflightVerdict, CommandError> {
    let mut scan = scan_for_launch(req)?;
    if let Some(run) = run {
        let checkout = req
            .checkout_path
            .as_deref()
            .filter(|path| !path.trim().is_empty())
            .unwrap_or(&req.repo_path);
        leave_out(&mut scan, run, checkout);
    }
    judge_launch(req, scan)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_holds_its_own_worktrees_and_no_others() {
        let race = RunSiblings::Race("race-1-0".into());
        assert!(race.holds("/r/.gitpulse/races/race-1-0/cand-1-claude", None));
        assert!(race.holds("/elsewhere/x", Some("race/race-1-0/cand-1-claude")));
        for (worktree, branch) in [
            ("/r/.gitpulse/races/race-1-01/cand-1", None),
            (
                "/r/.gitpulse/races/race-2-0/cand-1",
                Some("race/race-2-0/a"),
            ),
            ("/r/.gitpulse/campaigns/race-1-0/impl", None),
            ("/r/race-1-0/src", Some("feature/race-1-0")),
            ("", None),
        ] {
            assert!(!race.holds(worktree, branch), "{worktree} {branch:?}");
        }
        let campaign = RunSiblings::Campaign("camp-1".into());
        assert!(campaign.holds("/r/.gitpulse/campaigns/camp-1/impl", None));
        assert!(campaign.holds("/x", Some("campaign/camp-1/impl")));
        assert!(!campaign.holds("/x", Some("race/camp-1/impl")));
        // An empty id would hold every race.
        assert!(!RunSiblings::Race(String::new()).holds("/r/races/a/b", Some("race//b")));
    }

    #[test]
    fn a_run_reads_back_from_its_env_value_and_nothing_else_does() {
        for run in [
            RunSiblings::Race("race-1-0".into()),
            RunSiblings::Campaign("camp-1".into()),
        ] {
            assert_eq!(RunSiblings::parse(&run.to_env()), Some(run));
        }
        for value in ["", "race", "race/", "race/a/b", "lane/a", "/a"] {
            assert_eq!(RunSiblings::parse(value), None, "{value}");
        }
    }

    /// A launch that names no file waits only for the merges with its own checkout:
    /// two other worktrees that conflict are none of its business. One that names the
    /// file they conflict in is still stopped.
    #[test]
    fn a_launch_merges_only_the_pairs_it_is_judged_by() {
        let dir = crate::test_support::git_repo();
        let root = dir.path().canonicalize().unwrap();
        let git = |at: &std::path::Path, args: &[&str]| crate::test_support::git_in(at, args);
        std::fs::write(root.join("a.rs"), "one\n").unwrap();
        git(&root, &["add", "a.rs"]);
        git(&root, &["commit", "-q", "-m", "init"]);
        let lanes = tempfile::tempdir().unwrap();
        let lanes = lanes.path().canonicalize().unwrap();
        for branch in ["left", "right"] {
            let path = lanes.join(branch);
            git(
                &root,
                &[
                    "worktree",
                    "add",
                    "-q",
                    "-b",
                    branch,
                    path.to_str().unwrap(),
                ],
            );
            std::fs::write(path.join("a.rs"), format!("{branch}\n")).unwrap();
            git(&path, &["commit", "-q", "-am", branch]);
        }
        let request = |checkout: &std::path::Path, files: &[&str]| LaunchPreflightRequest {
            repo_path: root.to_str().unwrap().to_owned(),
            checkout_path: Some(checkout.to_str().unwrap().to_owned()),
            candidate_files: files.iter().map(|file| file.to_string()).collect(),
            ..Default::default()
        };
        let merged = |req: &LaunchPreflightRequest| {
            let report = scan_for_launch(req).unwrap().report;
            assert!(report.scan_errors.is_empty(), "{report:?}");
            report.odb_merge_conflicts.len()
        };

        let here = request(&root, &[]);
        assert_eq!(merged(&here), 0);
        assert!(
            !evaluate_launch_preflight_beside(&here, None)
                .unwrap()
                .blocked
        );

        let on_left = request(&lanes.join("left"), &[]);
        assert_eq!(merged(&on_left), 1);
        assert!(
            evaluate_launch_preflight_beside(&on_left, None)
                .unwrap()
                .blocked
        );
        let by_branch = LaunchPreflightRequest {
            target_branch: Some("right".into()),
            ..request(&root, &[])
        };
        assert_eq!(merged(&by_branch), 1);

        let naming_it = request(&root, &["a.rs"]);
        assert_eq!(merged(&naming_it), 1);
        let verdict = evaluate_launch_preflight_beside(&naming_it, None).unwrap();
        assert!(!verdict.odb_hits.is_empty(), "{verdict:?}");
    }

    /// One repository with a race of two and somebody else's worktree. What the
    /// other candidate holds does not stop a candidate; what the outsider holds
    /// does.
    #[test]
    fn a_candidate_is_checked_against_everybody_but_its_rivals() {
        let dir = crate::test_support::git_repo();
        let root = dir.path().canonicalize().unwrap();
        std::fs::write(root.join("a.rs"), "one\n").unwrap();
        crate::test_support::git_in(&root, &["add", "a.rs"]);
        crate::test_support::git_in(&root, &["commit", "-q", "-m", "init"]);
        let lanes = tempfile::tempdir().unwrap();
        let lanes = lanes.path().canonicalize().unwrap();
        let add = |place: &str, branch: &str| {
            let path = lanes.join(place);
            let text = path.to_str().unwrap().to_owned();
            crate::test_support::git_in(&root, &["worktree", "add", "-q", "-b", branch, &text]);
            path
        };
        let mine = add("races/race-1-0/cand-1", "race/race-1-0/cand-1");
        let rival = add("races/race-1-0/cand-2", "race/race-1-0/cand-2");
        let outsider = add("feature", "feature");
        let run = RunSiblings::Race("race-1-0".into());
        let ask = |run: Option<&RunSiblings>| {
            let checkout = mine.to_str().unwrap().to_owned();
            let req = LaunchPreflightRequest {
                repo_path: checkout.clone(),
                checkout_path: Some(checkout),
                candidate_files: vec!["a.rs".into()],
                ..Default::default()
            };
            evaluate_launch_preflight_beside(&req, run).unwrap()
        };

        std::fs::write(rival.join("a.rs"), "rival\n").unwrap();
        assert!(ask(None).blocked, "the fixture has no conflict");
        let beside = ask(Some(&run));
        assert!(!beside.blocked, "{beside:?}");

        std::fs::write(outsider.join("a.rs"), "outsider\n").unwrap();
        let blocked = ask(Some(&run));
        assert!(blocked.blocked, "{blocked:?}");
        assert!(blocked
            .dirty_hits
            .iter()
            .all(|hit| same_worktree_path(&hit.worktree, outsider.to_str().unwrap())));
    }
}
