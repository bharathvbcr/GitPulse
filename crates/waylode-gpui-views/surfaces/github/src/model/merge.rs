// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Merge order, merge plan, and the check that runs before a merge.

use waylode_gpui_views::kit::load::Turn;

use crate::wire::{PrDependencyPolicy, PrDryRunPlan, PrOrderReport, PullRequestInfo};

pub fn policy_help(policy: PrDependencyPolicy) -> &'static str {
    match policy {
        PrDependencyPolicy::Strict => "Nothing is ignored. A pull request waits for the one it is stacked on and for those its code depends on, which DevMap guesses.",
        PrDependencyPolicy::StackedOnly => "Ignored: code dependencies, which DevMap guesses. Still applied: stacked branches, conflicts, drafts, checks and branch protection.",
    }
}

pub fn ignored_dependency_lines(plan: &PrDryRunPlan) -> Vec<String> {
    plan.actions
        .iter()
        .filter(|step| !step.ignored_dependencies.is_empty())
        .map(|step| {
            let waits: Vec<String> = step
                .ignored_dependencies
                .iter()
                .map(|n| format!("#{n}"))
                .collect();
            format!(
                "PR #{} does not wait for {}",
                step.pr_number,
                waits.join(", ")
            )
        })
        .collect()
}

/// An approval counts only for the plan whose whole hash it names.
pub fn receipt_names_plan(receipt: &str, plan_hash: &str) -> bool {
    !plan_hash.is_empty() && receipt.to_lowercase().contains(&plan_hash.to_lowercase())
}

/// The merge order of one repository's open pull requests.
#[derive(Default)]
pub struct MergeOrder {
    pub order: Option<PrOrderReport>,
    pub loading: bool,
    pub error: Option<String>,
    repo: Option<String>,
    signature: String,
    turn: Turn,
}

/// A read to start: the repository, and the turn its answer must name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OrderRead {
    pub repo: String,
    pub turn: u64,
}

impl MergeOrder {
    fn clear(&mut self) {
        self.turn.next();
        self.order = None;
        self.loading = false;
        self.error = None;
    }

    /// Follows the list. Answers a read to start when the pull requests changed.
    pub fn sync(&mut self, repo: Option<&str>, prs: &[PullRequestInfo]) -> Option<OrderRead> {
        let same = self.repo.as_deref() == repo;
        let Some(path) = repo.filter(|_| !prs.is_empty()) else {
            if !(same && self.signature.is_empty()) {
                self.clear();
                self.repo = repo.map(str::to_string);
                self.signature.clear();
            }
            return None;
        };
        let listed: Vec<String> = prs
            .iter()
            .map(|pr| format!("{}:{}", pr.number, pr.updated_at))
            .collect();
        let next = format!("{path}|{}", listed.join(","));
        if next == self.signature {
            return None;
        }
        if !same {
            self.order = None;
        }
        self.repo = Some(path.to_string());
        self.signature = next;
        self.load()
    }

    pub fn load(&mut self) -> Option<OrderRead> {
        let repo = self.repo.clone()?;
        self.loading = true;
        self.error = None;
        Some(OrderRead {
            repo,
            turn: self.turn.next(),
        })
    }

    /// Takes an answer, unless a newer read replaced it. The last order stays
    /// through a failure.
    pub fn finish(&mut self, turn: u64, answer: Result<PrOrderReport, String>) -> bool {
        if !self.turn.is_current(turn) || !self.loading {
            return false;
        }
        self.loading = false;
        match answer {
            Ok(order) => self.order = Some(order),
            Err(error) => self.error = Some(error),
        }
        true
    }
}

/// The exact commit a press on Merge was about.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MergeTarget {
    pub repo: String,
    pub number: u64,
    pub head_oid: String,
}

/// What to do after one read of the preflight that Merge waits for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PreflightStep {
    /// Ask to merge. `false`: the read failed, and the host runs its own check.
    Ready {
        read: bool,
    },
    Again,
    Refused(&'static str),
}

pub const NOT_LOADED: &str = "The pull request is not loaded. Try Merge again.";
const MOVED: &str = "The pull request changed while its preflight was running. Look at the new commits, then try Merge again.";
const REFRESHING: &str = "The preflight check was still being refreshed. Try Merge again.";
const PREFLIGHT_READS: usize = 2;

/// Merging must use the head the person was looking at: a push that lands while
/// the preflight runs is not what they pressed Merge on.
pub fn after_preflight(
    pressed: &MergeTarget,
    now: Option<&MergeTarget>,
    read: bool,
    failed: bool,
    reads: usize,
) -> PreflightStep {
    if now != Some(pressed) {
        return PreflightStep::Refused(MOVED);
    }
    if read || failed {
        return PreflightStep::Ready { read };
    }
    if reads < PREFLIGHT_READS {
        PreflightStep::Again
    } else {
        PreflightStep::Refused(REFRESHING)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::wire::{PrOrderEntry, PrPlanAction};

    fn hash() -> String {
        "0123456789abcdef".repeat(4)
    }

    #[test]
    fn a_receipt_names_the_whole_hash() {
        let hash = hash();
        for receipt in [
            hash.clone(),
            hash.to_uppercase(),
            format!(" approved {hash}, thanks "),
        ] {
            assert!(receipt_names_plan(&receipt, &hash), "{receipt}");
        }
        for receipt in [
            "",
            "ok",
            &hash[..12],
            &hash[..63],
            &hash[1..],
            &"f".repeat(64),
        ] {
            assert!(!receipt_names_plan(receipt, &hash), "{receipt}");
        }
        assert!(!receipt_names_plan("anything", ""));
    }

    #[test]
    fn ignored_dependencies_are_named() {
        let step = |pr_number, ignored: &[u64]| PrPlanAction {
            pr_number,
            depends_on: vec![20, 21],
            ignored_dependencies: ignored.to_vec(),
            ..Default::default()
        };
        let plan = |actions| PrDryRunPlan {
            actions,
            ..Default::default()
        };
        assert_eq!(
            ignored_dependency_lines(&plan(vec![
                step(10, &[20, 21]),
                step(11, &[]),
                step(12, &[20])
            ])),
            [
                "PR #10 does not wait for #20, #21",
                "PR #12 does not wait for #20"
            ]
        );
        assert!(ignored_dependency_lines(&plan(vec![step(10, &[])])).is_empty());
    }

    #[test]
    fn the_policy_says_what_is_ignored_and_what_still_applies() {
        assert!(policy_help(PrDependencyPolicy::Strict).contains("Nothing is ignored"));
        let (ignored, applied) = policy_help(PrDependencyPolicy::StackedOnly)
            .split_once("Still applied:")
            .unwrap();
        assert!(ignored.contains("code dependencies, which DevMap guesses"));
        for kept in [
            "stacked branches",
            "conflicts",
            "drafts",
            "checks",
            "branch protection",
        ] {
            assert!(applied.contains(kept) && !ignored.contains(kept), "{kept}");
        }
    }

    fn prs(numbers: &[u64]) -> Vec<PullRequestInfo> {
        numbers
            .iter()
            .map(|n| PullRequestInfo {
                number: *n,
                updated_at: "2026-12-01T00:00:00Z".into(),
                ..Default::default()
            })
            .collect()
    }

    fn report(number: u64) -> PrOrderReport {
        PrOrderReport {
            ok: true,
            order: vec![PrOrderEntry {
                number,
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn the_order_is_read_once_for_one_list() {
        let mut order = MergeOrder::default();
        let read = order.sync(Some("/a"), &prs(&[1, 2])).unwrap();
        assert!(order.loading);
        assert_eq!(order.sync(Some("/a"), &prs(&[1, 2])), None);
        assert!(order.finish(read.turn, Ok(report(1))));
        assert_eq!(order.order, Some(report(1)));
        assert!(!order.loading);
    }

    #[test]
    fn a_changed_list_reads_again_and_drops_the_older_answer() {
        let mut order = MergeOrder::default();
        let old = order.sync(Some("/a"), &prs(&[1])).unwrap();
        let new = order.sync(Some("/a"), &prs(&[1, 2])).unwrap();
        assert!(order.finish(new.turn, Ok(report(2))));
        assert!(!order.finish(old.turn, Ok(report(1))));
        assert_eq!(order.order, Some(report(2)));
    }

    #[test]
    fn an_emptied_list_stops_the_read_and_a_returned_one_starts_another() {
        let mut order = MergeOrder::default();
        let read = order.sync(Some("/a"), &prs(&[1])).unwrap();
        assert_eq!(order.sync(Some("/a"), &[]), None);
        assert!(!order.loading);
        assert!(!order.finish(read.turn, Ok(report(1))));
        assert_eq!(order.order, None);
        assert!(order.sync(Some("/a"), &prs(&[1])).is_some());
    }

    #[test]
    fn an_empty_list_can_still_be_read_on_request() {
        let mut order = MergeOrder::default();
        assert_eq!(order.load(), None);
        assert_eq!(order.sync(Some("/a"), &[]), None);
        let read = order.load().unwrap();
        assert_eq!(read.repo, "/a");
        order.sync(Some("/a"), &[]);
        assert!(order.finish(read.turn, Ok(report(1))));
        order.sync(Some("/a"), &[]);
        assert_eq!(order.order, Some(report(1)));
        order.sync(Some("/b"), &[]);
        assert_eq!(order.order, None);
    }

    #[test]
    fn a_failed_refresh_keeps_the_last_order() {
        let mut order = MergeOrder::default();
        let read = order.sync(Some("/a"), &prs(&[1])).unwrap();
        order.finish(read.turn, Ok(report(1)));
        let again = order.load().unwrap();
        assert!(order.loading && order.order.is_some());
        order.finish(again.turn, Err("merge-tree failed".into()));
        assert_eq!(order.order, Some(report(1)));
        assert_eq!(order.error.as_deref(), Some("merge-tree failed"));
        let other = order.sync(Some("/b"), &prs(&[1])).unwrap();
        assert_eq!(other.repo, "/b");
        assert_eq!(order.order, None);
        assert_eq!(order.error, None);
    }

    fn at(head: &str, number: u64) -> MergeTarget {
        MergeTarget {
            repo: "/repo".into(),
            number,
            head_oid: head.into(),
        }
    }

    #[test]
    fn a_merge_is_only_for_the_head_that_was_pressed() {
        let pressed = at("seen", 7);
        for now in [Some(at("pushed", 7)), Some(at("seen", 8)), None] {
            let PreflightStep::Refused(why) =
                after_preflight(&pressed, now.as_ref(), true, false, 1)
            else {
                panic!("merged another head")
            };
            assert!(why.contains("changed while"));
        }
    }

    #[test]
    fn a_superseded_preflight_is_asked_for_twice() {
        let pressed = at("seen", 7);
        let step =
            |read, failed, reads| after_preflight(&pressed, Some(&pressed), read, failed, reads);
        assert_eq!(step(false, false, 1), PreflightStep::Again);
        assert_eq!(step(true, false, 2), PreflightStep::Ready { read: true });
        let PreflightStep::Refused(why) = step(false, false, 2) else {
            panic!("kept asking")
        };
        assert!(why.contains("still being refreshed"));
        assert_eq!(step(false, true, 1), PreflightStep::Ready { read: false });
    }
}
