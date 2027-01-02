// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Deleting merged branches and redundant tags, and putting branches back.
//! Ported from `BranchTagCleanup.svelte` and `repos/branchUndo.ts`. The
//! functions here block and run in the background.

use std::collections::{HashMap, HashSet};

use crate::backend::WorkBackend;
use crate::text::{clause, count};
use crate::wire::{BranchCleanupCandidate, BranchCleanupPlan, TagCleanupPlan};

/// Every branch is in exactly one group, or the plan does not describe the
/// repository and nothing may be deleted by it.
pub fn branches_add_up(plan: &BranchCleanupPlan) -> bool {
    plan.protected_branches + plan.unmerged_branches + plan.candidates.len()
        == plan.total_local_branches
}

pub fn tags_add_up(plan: &TagCleanupPlan) -> bool {
    plan.uncompared_tags + plan.retained_count + plan.deletable_count == plan.total_tags
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Tip {
    pub name: String,
    pub oid: String,
}

impl Tip {
    fn told(&self) -> String {
        format!("{} at {}", self.name, self.oid)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Deleted {
    pub asked: usize,
    pub deleted: usize,
    pub failures: Vec<String>,
    /// The branches that can be put back.
    pub tips: Vec<Tip>,
}

impl Deleted {
    pub fn summary(&self, one: &str, many: &str) -> String {
        if self.failures.is_empty() {
            let noun = if self.deleted == 1 { one } else { many };
            return format!("Deleted {} {noun}.", self.deleted);
        }
        format!(
            "Deleted {} of {}. {}",
            self.deleted,
            self.asked,
            self.failures.join("; ")
        )
    }
}

/// Git refuses a plain delete of a branch that was squashed or rebased in. Those
/// go to the clean that proves each again and keeps a backup.
pub fn delete_branches(
    backend: &dyn WorkBackend,
    repo: &str,
    picked: &[BranchCleanupCandidate],
) -> Deleted {
    let mut out = Deleted {
        asked: picked.len(),
        ..Default::default()
    };
    let (by_tree, by_ancestry): (Vec<_>, Vec<_>) = picked.iter().partition(|it| it.merged_by_tree);
    let tip = |it: &BranchCleanupCandidate| {
        let oid = it.tip_commit_id.clone();
        (!oid.is_empty()).then(|| Tip {
            name: it.name.clone(),
            oid,
        })
    };
    for it in by_ancestry {
        match backend.delete_branch(repo, &it.name, false) {
            Ok(_) => {
                out.deleted += 1;
                out.tips.extend(tip(it));
            }
            Err(error) => out
                .failures
                .push(format!("{}: {}", it.name, clause(&error))),
        }
    }
    if by_tree.is_empty() {
        return out;
    }
    let names: Vec<String> = by_tree.iter().map(|it| it.name.clone()).collect();
    let done = match backend.deadbranch_clean(repo, &names, false, true) {
        Ok(done) => done.output,
        Err(error) => {
            out.failures
                .push(format!("{}: {}", names.join(", "), clause(&error)));
            return out;
        }
    };
    let gone: HashSet<&str> = done.deleted.iter().map(String::as_str).collect();
    let failed: HashSet<&str> = done.failed.iter().map(|(name, _)| name.as_str()).collect();
    out.failures.extend(
        done.failed
            .iter()
            .map(|(name, why)| format!("{name}: {}", clause(why))),
    );
    for it in by_tree {
        if gone.contains(it.name.as_str()) {
            out.deleted += 1;
            out.tips.extend(tip(it));
        } else if !failed.contains(it.name.as_str()) {
            out.failures.push(format!(
                "{}: not deleted (no longer provably merged)",
                it.name
            ));
        }
    }
    out
}

pub fn delete_tags(backend: &dyn WorkBackend, repo: &str, names: &[String]) -> Deleted {
    let mut out = Deleted {
        asked: names.len(),
        ..Default::default()
    };
    for name in names {
        match backend.delete_tag(repo, name) {
            Ok(_) => out.deleted += 1,
            Err(error) => out.failures.push(format!("{name}: {}", clause(&error))),
        }
    }
    out
}

/// The offer to put deleted branches back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Undo {
    pub message: String,
    total: usize,
    missing: Vec<Tip>,
    /// A newer deleted branch had the same name, so these cannot come back.
    lost: Vec<Tip>,
}

impl Undo {
    pub fn offer(tips: Vec<Tip>) -> Option<Self> {
        let message = match tips.as_slice() {
            [] => return None,
            [one] => format!("Deleted branch \"{}\"", one.name),
            many => format!("Deleted {} merged branches", many.len()),
        };
        let newest: HashMap<&str, usize> = tips
            .iter()
            .enumerate()
            .map(|(at, tip)| (tip.name.as_str(), at))
            .collect();
        let keep: Vec<bool> = tips
            .iter()
            .enumerate()
            .map(|(at, tip)| newest[tip.name.as_str()] == at)
            .collect();
        let total = tips.len();
        let (mut missing, mut lost) = (Vec::new(), Vec::new());
        for (tip, keep) in tips.into_iter().zip(keep) {
            if keep {
                missing.push(tip)
            } else {
                lost.push(tip)
            }
        }
        Some(Self {
            message,
            total,
            missing,
            lost,
        })
    }

    /// Tries every branch that is still missing. The offer ends when all are
    /// back; a failure keeps it for the rest.
    pub fn run(mut self, backend: &dyn WorkBackend, repo: &str) -> Undone {
        let mut failures = Vec::new();
        self.missing.retain(|tip| {
            let Err(error) = backend.create_branch(repo, &tip.name, Some(&tip.oid)) else {
                return false;
            };
            failures.push(format!("{} ({})", tip.told(), clause(&error)));
            true
        });
        let (total, back) = (
            self.total,
            self.total - self.lost.len() - self.missing.len(),
        );
        let of = count(total, "branch").replace("branchs", "branches");
        let lost = self
            .lost
            .iter()
            .map(|tip| format!("{} (a newer deleted branch has the same name)", tip.told()));
        let lost: Vec<_> = lost.collect();
        let lost = if lost.is_empty() {
            String::new()
        } else {
            format!(" Not restorable: {}.", lost.join("; "))
        };
        if failures.is_empty() {
            let message = if lost.is_empty() {
                format!("Restored {of}.")
            } else {
                format!("Restored {back} of {of}.{lost}")
            };
            return Undone {
                message,
                ok: lost.is_empty(),
                rest: None,
            };
        }
        let head = match (back, total) {
            (0, 1) => "Couldn't restore the branch.".into(),
            (0, _) => format!("Couldn't restore any of the {of}."),
            _ => format!("Restored {back} of {of}."),
        };
        let message = format!("{head} Failed: {}.{lost}", failures.join("; "));
        Undone {
            message,
            ok: false,
            rest: Some(self),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Undone {
    pub message: String,
    pub ok: bool,
    /// What can be tried again.
    pub rest: Option<Undo>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::Scripted;
    use crate::wire::{DeadbranchCleanResult, Guarded};

    fn it(name: &str, merged_by_tree: bool) -> BranchCleanupCandidate {
        BranchCleanupCandidate {
            name: name.into(),
            tip_commit_id: format!("{name}-tip"),
            merged_by_tree,
            ..Default::default()
        }
    }

    fn tip(name: &str, oid: &str) -> Tip {
        Tip {
            name: name.into(),
            oid: oid.into(),
        }
    }

    #[test]
    fn a_plan_that_does_not_add_up_is_noticed() {
        let plan = BranchCleanupPlan {
            total_local_branches: 4,
            protected_branches: 1,
            unmerged_branches: 2,
            candidates: vec![it("a", false)],
            ..Default::default()
        };
        assert!(branches_add_up(&plan));
        assert!(!branches_add_up(&BranchCleanupPlan {
            total_local_branches: 5,
            ..plan
        }));
        let tags = TagCleanupPlan {
            total_tags: 3,
            uncompared_tags: 1,
            retained_count: 1,
            deletable_count: 1,
            ..Default::default()
        };
        assert!(tags_add_up(&tags));
        assert!(!tags_add_up(&TagCleanupPlan {
            retained_count: 2,
            ..tags
        }));
    }

    #[test]
    fn squashed_branches_go_to_the_clean_that_proves_them() {
        let host = Scripted::new();
        let done = DeadbranchCleanResult {
            deleted: vec!["sq".into()],
            failed: vec![("held".into(), "checked out.".into())],
        };
        host.on("delete_branch", Guarded::allowed(()))
            .on("deadbranch_clean", Guarded::allowed(done));
        let picked = [
            it("a", false),
            it("sq", true),
            it("held", true),
            it("moved", true),
        ];
        let out = delete_branches(host.as_ref(), "/r", &picked);
        assert_eq!((out.asked, out.deleted), (4, 2));
        assert_eq!(out.tips, [tip("a", "a-tip"), tip("sq", "sq-tip")]);
        assert_eq!(
            out.summary("merged branch", "merged branches"),
            "Deleted 2 of 4. held: checked out; moved: not deleted (no longer provably merged)"
        );
        let plain = host.calls("delete_branch");
        assert_eq!((plain.len(), &plain[0]["force"]), (1, &false.into()));
        let clean = &host.calls("deadbranch_clean")[0];
        assert_eq!(
            (&clean["force"], &clean["create_backup"]),
            (&false.into(), &true.into())
        );
    }

    #[test]
    fn a_failed_delete_does_not_stop_the_rest() {
        let host = Scripted::new();
        host.fail("delete_branch", "not merged")
            .then("delete_branch", Guarded::allowed(()));
        let out = delete_branches(host.as_ref(), "/r", &[it("a", false), it("b", false)]);
        assert_eq!((out.deleted, out.tips.len(), out.failures.len()), (1, 1, 1));
        assert!(host.calls("deadbranch_clean").is_empty());
        host.on("delete_tag", Guarded::allowed(()));
        let out = delete_tags(host.as_ref(), "/r", &["v1".into()]);
        assert_eq!(out.summary("tag", "tags"), "Deleted 1 tag.");
    }

    #[test]
    fn undo_restores_what_is_missing_and_offers_the_rest_again() {
        assert_eq!(Undo::offer(Vec::new()), None);
        let host = Scripted::new();
        host.on("create_branch", Guarded::allowed(()))
            .then("create_branch", ());
        let undo = Undo::offer(vec![tip("a", "1"), tip("b", "2")]).unwrap();
        assert_eq!(undo.message, "Deleted 2 merged branches");
        let done = undo.run(host.as_ref(), "/r");
        assert!(
            !done.ok
                && done
                    .message
                    .starts_with("Restored 1 of 2 branches. Failed: b at 2 (")
        );
        host.on("create_branch", Guarded::allowed(()))
            .forget_calls();
        let done = done.rest.unwrap().run(host.as_ref(), "/r");
        assert_eq!((done.ok, done.rest), (true, None));
        let calls = host.calls("create_branch");
        assert_eq!((calls.len(), &calls[0]["start_point"]), (1, &"2".into()));
    }

    #[test]
    fn two_tips_of_one_name_cannot_both_come_back() {
        let host = Scripted::new();
        host.on("create_branch", Guarded::allowed(()));
        let done = Undo::offer(vec![tip("a", "1"), tip("a", "2")])
            .unwrap()
            .run(host.as_ref(), "/r");
        assert!(done.message.contains("Not restorable: a at 1") && done.rest.is_none());
        assert_eq!(host.calls("create_branch")[0]["start_point"], "2");
    }
}
