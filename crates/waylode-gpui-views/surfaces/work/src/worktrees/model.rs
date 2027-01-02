// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The rules of the worktree list, ported from `worktrees/reviewQueue.ts`,
//! `worktrees/relocate.ts`, `branches/worktreeRow.ts`, `branches/types.ts`,
//! `workbench/attemptBranch.ts` and `workbench/landQueueWatch.ts`.

use std::collections::{BTreeMap, HashMap, HashSet};

use crate::backend::WorkBackend;
use crate::text::count;
use crate::wire::{
    BranchInfo, LandQueueStatusSnapshot, MergeTeardownResult, MovedByHand, Relocation,
    RepairPreview, SubmoduleList, WorktreeCreated, WorktreeInfo, WorktreeMergeBatchLane,
    WorktreeMergeBatchOutcome, WorktreeRemoval,
};

/// A task's own branch lands as one commit unless the person says otherwise.
pub fn squashes_by_default(branch: Option<&str>) -> bool {
    branch.is_some_and(|name| name.starts_with("gitpulse/"))
}

pub const SQUASH_DETAIL: &str =
    "Combine the source's changes into a single new commit with no merge parent (--squash).";

pub fn is_dirty(wt: &WorktreeInfo) -> bool {
    wt.dirty_files.is_some_and(|files| files > 0)
}

/// Nothing uncommitted, as measured, and commits of its own.
pub fn is_clean_ahead(wt: &WorktreeInfo) -> bool {
    !wt.is_main
        && !wt.is_bare
        && wt.branch.is_some()
        && wt.dirty_files == Some(0)
        && wt.main_divergence.as_ref().is_some_and(|d| d.ahead > 0)
}

pub fn review_queue(worktrees: &[WorktreeInfo]) -> Vec<&WorktreeInfo> {
    worktrees
        .iter()
        .filter(|wt| is_dirty(wt) || is_clean_ahead(wt))
        .collect()
}

/// What a lane's commits are read against: the branch they were counted from,
/// else the default one. `None` when neither is there to compare with.
pub fn lane_review_base(
    branches: &[BranchInfo],
    lane: &str,
    default_branch: Option<&str>,
) -> Option<String> {
    let local = |name: &str| branches.iter().find(|b| !b.is_remote && b.name == name);
    let counted = local(lane).and_then(|b| b.compared_to.as_deref());
    let name = counted.or(default_branch).filter(|name| !name.is_empty())?;
    if local(name).is_some() {
        return Some(name.into());
    }
    let tracked = branches.iter().filter(|b| b.is_remote);
    let of = |b: &&BranchInfo| {
        b.remote_name
            .as_ref()
            .is_some_and(|r| b.name == format!("{r}/{name}"))
    };
    tracked.into_iter().find(of).map(|b| b.name.clone())
}

/// The next one in either direction, around the end.
pub fn step_review<'a>(
    queue: &[&'a WorktreeInfo],
    at: Option<&str>,
    forward: bool,
) -> Option<&'a WorktreeInfo> {
    let found = at.and_then(|path| queue.iter().position(|wt| wt.path == path));
    let n = queue.len();
    let next = match found {
        None if forward => 0,
        None => n.checked_sub(1)?,
        Some(at) if forward => (at + 1) % n,
        Some(at) => (at + n - 1) % n,
    };
    queue.get(next).copied()
}

pub fn can_land(wt: &WorktreeInfo) -> bool {
    !wt.is_main && !wt.is_bare && !wt.is_locked && wt.branch.is_some() && wt.dirty_files == Some(0)
}

pub fn merge_lanes(
    worktrees: &[WorktreeInfo],
    selected: &HashSet<String>,
    verify: bool,
) -> Vec<WorktreeMergeBatchLane> {
    let chosen = worktrees
        .iter()
        .filter(|wt| selected.contains(&wt.path) && !wt.is_main);
    chosen
        .filter_map(|wt| {
            let branch = wt.branch.clone()?;
            Some(WorktreeMergeBatchLane {
                worktree_path: Some(wt.path.clone()),
                source_oid: Some(wt.head.clone()).filter(|head| !head.is_empty()),
                squash: Some(squashes_by_default(Some(&branch))),
                commit_message: None,
                hot_files: None,
                verify_in_scratch: Some(verify),
                branch,
            })
        })
        .collect()
}

/// A local branch, and the worktree that keeps every other one from having it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExistingBranch {
    pub name: String,
    pub held_by: Option<String>,
}

/// The free ones first.
pub fn existing_branches(
    branches: &[BranchInfo],
    worktrees: &[WorktreeInfo],
) -> Vec<ExistingBranch> {
    let holders: HashMap<&str, &str> = worktrees
        .iter()
        .filter_map(|wt| Some((wt.branch.as_deref()?, wt.name.as_str())))
        .collect();
    let local = branches
        .iter()
        .filter(|b| !b.is_remote)
        .map(|b| ExistingBranch {
            name: b.name.clone(),
            held_by: holders.get(b.name.as_str()).map(|name| name.to_string()),
        });
    let (held, mut free): (Vec<_>, Vec<_>) = local.partition(|b| b.held_by.is_some());
    free.extend(held);
    free
}

pub fn row_title(wt: &WorktreeInfo) -> String {
    let changes = match (wt.dirty_files, &wt.scan_note) {
        (Some(n), _) => format!("{n} change(s)"),
        (None, Some(note)) => note.clone(),
        (None, None) => "not scanned".into(),
    };
    let branch = wt.branch.as_deref().unwrap_or("detached");
    let mut lines = vec![wt.path.clone(), format!("{branch} \u{b7} {changes}")];
    lines.extend(wt.scan_note.clone().filter(|_| wt.dirty_files.is_some()));
    let because = |what: &str, why: &Option<String>| match why {
        Some(why) => format!("{what}: {why}"),
        None => what.to_string(),
    };
    lines.extend(wt.is_locked.then(|| because("Locked", &wt.lock_reason)));
    lines.extend(
        wt.is_prunable
            .then(|| because("Can be pruned", &wt.prunable_reason)),
    );
    lines.join("\n")
}

const NO_REASON: &str = "no reason was given";

fn said(why: &Option<String>) -> &str {
    why.as_deref().unwrap_or(NO_REASON)
}

fn leftovers(problems: &[String]) -> Option<String> {
    (!problems.is_empty()).then(|| {
        format!(
            "Leftover files from an earlier worktree removal couldn't be cleared: {}",
            problems.join("; ")
        )
    })
}

/// What a create left undone, one sentence for each.
pub fn create_notices(done: &WorktreeCreated) -> Vec<String> {
    let caches = done.cache_error.as_ref().map(|why| {
        format!("The worktree was created, but its build caches were not copied: {why}")
    });
    let hook = done.hook_error.as_ref().map(|why| {
        format!("The worktree was created, but its post-create hook did not finish, so it may not be set up: {why}")
    });
    [
        caches,
        done.clone_budget.clone(),
        hook,
        done.hook_notice.clone(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

pub fn remove_notices(done: &WorktreeRemoval) -> Vec<String> {
    let hook = done.hook_error.as_ref().map(|why| {
        format!("The worktree was removed, but its pre-remove hook did not finish, so what it takes down may still be there: {why}")
    });
    let all = [
        done.cleanup_error.clone(),
        leftovers(&done.sweep_problems),
        hook,
        done.hook_notice.clone(),
    ];
    all.into_iter().flatten().collect()
}

pub fn merge_notices(done: &MergeTeardownResult) -> Vec<String> {
    let kept = if !done.worktree_removed {
        Some(format!(
            "Merged, but the worktree was not removed: {}. The merge stands; remove the worktree when it is free.",
            said(&done.removal_error)
        ))
    } else if !done.branch_deleted {
        Some(format!(
            "Merged and the worktree was removed, but the branch was kept: {}",
            said(&done.branch_error)
        ))
    } else {
        None
    };
    let hook = done.hook_error.as_ref().map(|why| {
        format!("The merge and teardown finished, but the post-merge hook did not: {why}")
    });
    let all = [
        done.cleanup_error.clone(),
        leftovers(&done.sweep_problems),
        kept,
        hook,
        done.hook_notice.clone(),
        done.checkout_note.clone(),
        done.scan_note.clone(),
    ];
    all.into_iter().flatten().collect()
}

/// What a repair writes that the person has to know of first. `None`: nothing.
pub fn repair_question(moved: Option<&MovedByHand>, preview: &RepairPreview) -> Option<String> {
    let mut parts = Vec::new();
    if let Some(moved) = moved {
        parts.push(format!("Git changes the .git file in\n{}\nand records that folder as the worktree that was at\n{}\n\nThe folder has to be this repository's. A worktree of another repository would be taken from it.", moved.now_at, moved.recorded));
    }
    if !preview.gets_git_file.is_empty() {
        parts.push(format!("Git has a worktree recorded in each of these folders, but its .git file is missing. A repair writes one, and the folder is that worktree again:\n{}", preview.gets_git_file.join("\n")));
    }
    if moved.is_none() && preview.link_gets_absolute {
        parts.push("This repository is a submodule. Git also makes its link to the repository around it absolute. If you move that repository later, run git submodule absorbgitdirs or git submodule update there.".into());
    }
    (!parts.is_empty()).then(|| parts.join("\n\n"))
}

pub fn not_followed_notice(done: &Relocation) -> Option<String> {
    if done.not_followed.is_empty() {
        return None;
    }
    let parts = done
        .not_followed
        .iter()
        .map(|one| format!("{} ({})", one.what, one.why));
    Some(format!(
        "The worktree is at its new place, but this still names the old folder: {}",
        parts.collect::<Vec<_>>().join("; ")
    ))
}

/// Said unless the folder is known to have no submodules.
pub fn submodule_loss_note(listed: &Result<SubmoduleList, String>) -> Option<&'static str> {
    let none = listed
        .as_ref()
        .is_ok_and(|list| !list.truncated && list.submodules.is_empty());
    (!none).then_some("Commits in its submodules are deleted too, so push the ones you need first.")
}

pub fn run_state_label(state: &str) -> &str {
    match state {
        "prepared" => "Prepared",
        "starting" => "Starting",
        "running" => "Running",
        "exited" => "Exited",
        "failed" => "Couldn't start the run",
        "cancelled" => "Canceled",
        "unresolved" => "Unresolved",
        other => other,
    }
}

/// What one lane's landing counted, when any of it is worth a line.
pub fn outcome_telemetry(out: &WorktreeMergeBatchOutcome) -> Option<String> {
    let counts = [
        out.speculative_train_hits,
        out.train_invalidations,
        out.bisection_steps,
        out.tree_verify_cache_hits,
        out.cas_attempts,
    ];
    counts.iter().any(|n| *n > 0).then(|| {
        format!(
            "hits {} \u{b7} inv {} \u{b7} bisect {} (d{}) \u{b7} cache {} \u{b7} cas {}",
            counts[0], counts[1], counts[2], out.bisection_depth, counts[3], counts[4]
        )
    })
}

/// The sentence after a batch, and whether everything landed.
pub fn batch_sentence(outcomes: &[WorktreeMergeBatchOutcome], target: &str) -> (String, bool) {
    let landed = outcomes.iter().filter(|out| out.ok).count();
    let held = outcomes.len() - landed;
    if held == 0 {
        (
            format!("Landed {} into {target}.", count(landed, "worktree")),
            true,
        )
    } else {
        (
            format!("Land Queue: {landed} landed, {held} held/failed."),
            false,
        )
    }
}

pub fn sparse_paths(text: &str) -> Option<Vec<String>> {
    let paths = text
        .split(',')
        .map(str::trim)
        .filter(|path| !path.is_empty());
    let paths: Vec<String> = paths.map(str::to_string).collect();
    (!paths.is_empty()).then_some(paths)
}

/// The most ids one read of scopes takes.
const MAX_SCOPE_IDS: usize = 64;

/// The declared scope of each of these tasks, each asked for once.
pub fn read_scopes(
    backend: &dyn WorkBackend,
    repo: &str,
    ids: impl IntoIterator<Item = String>,
) -> Result<HashMap<String, crate::wire::TaskScope>, String> {
    let ids: Vec<String> = ids
        .into_iter()
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut found = HashMap::new();
    for some in ids.chunks(MAX_SCOPE_IDS) {
        let scopes = backend.task_scopes(repo, some)?;
        found.extend(scopes.into_iter().map(|scope| (scope.id.clone(), scope)));
    }
    Ok(found)
}

/// Follows one repository's merge train, from the host's events and from asking.
#[derive(Default)]
pub struct TrainWatch {
    shown: Option<LandQueueStatusSnapshot>,
    /// Events from before the first answer, when nobody knows yet whose they are.
    waiting: BTreeMap<String, LandQueueStatusSnapshot>,
}

impl TrainWatch {
    pub fn shown(&self) -> Option<&LandQueueStatusSnapshot> {
        self.shown.as_ref()
    }

    /// An event of any repository. True when what is shown changed.
    pub fn event(&mut self, event: LandQueueStatusSnapshot) -> bool {
        let Some(shown) = &mut self.shown else {
            self.waiting.insert(event.repo_key.clone(), event);
            return false;
        };
        if event.repo_key != shown.repo_key || event.timestamp_ms < shown.timestamp_ms {
            return false;
        }
        // Only the question answers with the mode.
        let mode = std::mem::take(&mut shown.post_land_restack_mode);
        *shown = LandQueueStatusSnapshot {
            post_land_restack_mode: mode,
            ..event
        };
        true
    }

    pub fn answer(&mut self, answer: LandQueueStatusSnapshot) {
        let mode = answer.post_land_restack_mode.clone();
        let (key, at) = (answer.repo_key.clone(), answer.timestamp_ms);
        let newer = self.shown.take().filter(|shown| shown.timestamp_ms > at);
        let shown = newer.unwrap_or(answer);
        self.shown = Some(LandQueueStatusSnapshot {
            post_land_restack_mode: mode,
            ..shown
        });
        let waiting = std::mem::take(&mut self.waiting).remove(&key);
        // On a tie the answer stands: it also knows of a train that stopped without a word.
        if let Some(event) = waiting.filter(|event| event.timestamp_ms > at) {
            self.event(event);
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::wire::{NotFollowed, SubmoduleInfo, WorktreeDivergence};

    pub(crate) fn wt(name: &str) -> WorktreeInfo {
        WorktreeInfo {
            path: format!("/w/{name}"),
            name: name.into(),
            branch: Some(format!("feat/{name}")),
            head: "abc1234".into(),
            dirty_files: Some(0),
            ..Default::default()
        }
    }

    fn names(list: &[&WorktreeInfo]) -> Vec<String> {
        list.iter().map(|wt| wt.name.clone()).collect()
    }

    fn list() -> Vec<WorktreeInfo> {
        vec![
            WorktreeInfo {
                is_main: true,
                branch: Some("main".into()),
                ..wt("main")
            },
            WorktreeInfo {
                dirty_files: Some(3),
                ..wt("a")
            },
            wt("b"),
            WorktreeInfo {
                dirty_files: Some(1),
                branch: Some("gitpulse/task-c".into()),
                ..wt("c")
            },
            WorktreeInfo {
                is_locked: true,
                ..wt("d")
            },
        ]
    }

    #[test]
    fn the_queue_steps_around_its_ends() {
        let list = list();
        let queue = review_queue(&list);
        assert_eq!(names(&queue), ["a", "c"]);
        let step = |at: &str, forward| step_review(&queue, Some(at), forward).unwrap().name.clone();
        assert_eq!(step("/w/main", true), "a");
        assert_eq!(step("/w/main", false), "c");
        assert_eq!(step("/w/a", true), "c");
        assert_eq!(step("/w/c", true), "a");
        assert_eq!(step("/w/a", false), "c");
        assert!(step_review(&[], None, true).is_none() && step_review(&[], None, false).is_none());
    }

    #[test]
    fn clean_lanes_with_commits_queue_beside_the_dirty_ones() {
        let ahead = |ahead, behind| Some(WorktreeDivergence { ahead, behind });
        let list = [
            WorktreeInfo {
                is_main: true,
                main_divergence: ahead(2, 1),
                ..wt("main")
            },
            WorktreeInfo {
                dirty_files: Some(3),
                main_divergence: ahead(2, 1),
                ..wt("dirty")
            },
            WorktreeInfo {
                main_divergence: ahead(2, 1),
                ..wt("ahead")
            },
            WorktreeInfo {
                main_divergence: ahead(0, 2),
                ..wt("behind")
            },
            WorktreeInfo {
                branch: None,
                main_divergence: ahead(2, 1),
                ..wt("detached")
            },
            WorktreeInfo {
                dirty_files: None,
                main_divergence: ahead(2, 1),
                ..wt("unread")
            },
            wt("unmeasured"),
        ];
        let clean: Vec<_> = list.iter().filter(|wt| is_clean_ahead(wt)).collect();
        assert_eq!(names(&clean), ["ahead"]);
        assert_eq!(names(&review_queue(&list)), ["dirty", "ahead"]);
    }

    #[test]
    fn a_lane_is_read_from_the_branch_its_commits_were_counted_against() {
        let branch = |name: &str| BranchInfo {
            name: name.into(),
            ..Default::default()
        };
        let lane = BranchInfo {
            compared_to: Some("main".into()),
            ..branch("feat/a")
        };
        let tracked = BranchInfo {
            is_remote: true,
            remote_name: Some("origin".into()),
            ..branch("origin/main")
        };
        let base = |branches: &[BranchInfo], default| lane_review_base(branches, "feat/a", default);
        let all = [lane.clone(), tracked.clone(), branch("main")];
        assert_eq!(base(&all, Some("main")).as_deref(), Some("main"));
        let no_local = [lane.clone(), branch("feat/b"), tracked];
        assert_eq!(
            base(&no_local, Some("feat/b")).as_deref(),
            Some("origin/main")
        );
        assert_eq!(base(&[lane, branch("feat/b")], Some("feat/b")), None);
        // An older Git measures nothing, so the default branch names the base.
        let unmeasured = [branch("feat/a"), branch("main")];
        assert_eq!(base(&unmeasured, Some("main")).as_deref(), Some("main"));
        assert_eq!(base(&[], None), None);
    }

    #[test]
    fn only_clean_linked_worktrees_land() {
        let mut list = list();
        let eligible: Vec<_> = list.iter().filter(|wt| can_land(wt)).collect();
        assert_eq!(names(&eligible), ["b"]);
        list.push(WorktreeInfo {
            branch: Some("gitpulse/task-e".into()),
            head: "deadbeef".into(),
            ..wt("e")
        });
        let chosen = ["/w/b", "/w/e", "/w/main"].map(String::from).into();
        let lanes = merge_lanes(&list, &chosen, true);
        let seen: Vec<_> = lanes
            .iter()
            .map(|l| (l.branch.as_str(), l.squash, l.source_oid.as_deref()))
            .collect();
        assert_eq!(
            seen,
            [
                ("feat/b", Some(false), Some("abc1234")),
                ("gitpulse/task-e", Some(true), Some("deadbeef"))
            ]
        );
        assert!(lanes
            .iter()
            .all(|lane| lane.verify_in_scratch == Some(true)));
    }

    #[test]
    fn a_held_branch_names_its_worktree() {
        let branch = |name: &str| BranchInfo {
            name: name.into(),
            ..Default::default()
        };
        let remote = BranchInfo {
            is_remote: true,
            ..branch("origin/feature")
        };
        let repo = WorktreeInfo {
            branch: Some("main".into()),
            ..wt("repo")
        };
        let scratch = WorktreeInfo {
            branch: None,
            ..wt("scratch")
        };
        let got = existing_branches(
            &[branch("main"), branch("feature"), remote],
            &[repo, scratch],
        );
        let got: Vec<_> = got
            .iter()
            .map(|b| (b.name.as_str(), b.held_by.as_deref()))
            .collect();
        assert_eq!(got, [("feature", None), ("main", Some("repo"))]);
    }

    #[test]
    fn a_title_never_calls_an_unscanned_worktree_unchanged() {
        let row = WorktreeInfo {
            dirty_files: Some(2),
            branch: Some("a".into()),
            ..wt("a")
        };
        assert_eq!(row_title(&row), "/w/a\na \u{b7} 2 change(s)");
        let noted = WorktreeInfo {
            scan_note: Some("no diff".into()),
            ..row.clone()
        };
        assert_eq!(row_title(&noted), "/w/a\na \u{b7} 2 change(s)\nno diff");
        let unread = WorktreeInfo {
            dirty_files: None,
            branch: None,
            ..row.clone()
        };
        assert_eq!(row_title(&unread), "/w/a\ndetached \u{b7} not scanned");
        let past = WorktreeInfo {
            dirty_files: None,
            scan_note: Some("past the limit".into()),
            ..row.clone()
        };
        assert_eq!(row_title(&past), "/w/a\na \u{b7} past the limit");
        let locked = WorktreeInfo {
            is_locked: true,
            ..row.clone()
        };
        assert!(row_title(&locked).ends_with("\nLocked"));
        let held = WorktreeInfo {
            lock_reason: Some("held by an agent".into()),
            ..locked
        };
        assert!(row_title(&held).ends_with("\nLocked: held by an agent"));
        let gone = Some("its folder is gone".into());
        let prunable = WorktreeInfo {
            is_prunable: true,
            prunable_reason: gone,
            ..row
        };
        assert!(row_title(&prunable).ends_with("\nCan be pruned: its folder is gone"));
    }

    #[test]
    fn a_step_left_undone_is_said() {
        assert!(create_notices(&WorktreeCreated::default()).is_empty());
        let created = WorktreeCreated {
            cache_error: Some("no room".into()),
            hook_error: Some("exit 1".into()),
            ..Default::default()
        };
        let said = create_notices(&created);
        assert!(
            said[0].contains("caches were not copied: no room") && said[1].contains("post-create")
        );
        let clean = MergeTeardownResult {
            worktree_removed: true,
            branch_deleted: true,
            ..Default::default()
        };
        assert!(merge_notices(&clean).is_empty());
        let kept = MergeTeardownResult {
            branch_deleted: false,
            ..clean.clone()
        };
        assert!(merge_notices(&kept)[0].ends_with("the branch was kept: no reason was given"));
        let stays = MergeTeardownResult {
            worktree_removed: false,
            ..kept
        };
        assert!(merge_notices(&stays)[0].starts_with("Merged, but the worktree was not removed"));
        let swept = WorktreeRemoval {
            sweep_problems: vec!["a".into(), "b".into()],
            ..Default::default()
        };
        assert!(remove_notices(&swept)[0].ends_with("couldn't be cleared: a; b"));
    }

    #[test]
    fn a_repair_names_every_folder_it_writes_into() {
        let mends = |files: &[&str], link| RepairPreview {
            gets_git_file: files.iter().map(|f| f.to_string()).collect(),
            link_gets_absolute: link,
        };
        let moved = MovedByHand {
            recorded: "/w/old".into(),
            now_at: "/w/new".into(),
        };
        assert_eq!(repair_question(None, &mends(&[], false)), None);
        let by_hand = repair_question(Some(&moved), &mends(&[], true)).unwrap();
        assert!(!by_hand.contains("submodule"));
        for part in ["/w/old", "/w/new", "has to be this repository's"] {
            assert!(by_hand.contains(part));
        }
        let link = repair_question(None, &mends(&[], true)).unwrap();
        assert!(link.contains("git submodule absorbgitdirs"));
        let both = repair_question(Some(&moved), &mends(&["/w/x", "/w/y"], false)).unwrap();
        assert!(both.contains("/w/new") && both.contains("/w/x\n/w/y"));
    }

    #[test]
    fn what_did_not_follow_a_move_is_named() {
        assert_eq!(not_followed_notice(&Relocation::default()), None);
        let left = NotFollowed {
            what: "its race".into(),
            why: "the disk is full".into(),
        };
        let done = Relocation {
            not_followed: vec![left],
            ..Default::default()
        };
        assert!(not_followed_notice(&done)
            .unwrap()
            .contains("its race (the disk is full)"));
    }

    #[test]
    fn submodules_that_could_not_be_listed_count_as_there() {
        assert_eq!(submodule_loss_note(&Ok(SubmoduleList::default())), None);
        assert!(submodule_loss_note(&Err("no".into())).is_some());
        let cut = SubmoduleList {
            truncated: true,
            ..Default::default()
        };
        assert!(submodule_loss_note(&Ok(cut)).is_some());
        let one = SubmoduleList {
            submodules: vec![SubmoduleInfo::default()],
            truncated: false,
        };
        assert!(submodule_loss_note(&Ok(one)).is_some());
    }

    fn train(repo: &str, transition: &str, at: u64) -> LandQueueStatusSnapshot {
        LandQueueStatusSnapshot {
            repo_key: format!("/{repo}/.git"),
            transition: transition.into(),
            timestamp_ms: at,
            ..Default::default()
        }
    }

    fn answer(repo: &str, transition: &str, at: u64) -> LandQueueStatusSnapshot {
        LandQueueStatusSnapshot {
            post_land_restack_mode: "auto".into(),
            ..train(repo, transition, at)
        }
    }

    fn at(watch: &TrainWatch) -> &str {
        watch.shown().map_or("", |shown| &shown.transition)
    }

    #[test]
    fn a_train_is_followed_by_repository_and_by_time() {
        let mut watch = TrainWatch::default();
        watch.answer(answer("app", "verifying", 10));
        assert!(!watch.event(train("other", "landing", 20)));
        assert!(watch.event(train("app", "idle", 30)));
        assert_eq!(at(&watch), "idle");
        assert_eq!(watch.shown().unwrap().post_land_restack_mode, "auto");
    }

    #[test]
    fn a_late_answer_does_not_replace_a_newer_event() {
        let mut watch = TrainWatch::default();
        // Before the first answer nobody knows whose events these are.
        watch.event(train("other", "landing", 40));
        watch.event(train("app", "idle", 30));
        assert!(watch.shown().is_none());
        watch.answer(answer("app", "verifying", 10));
        assert_eq!(at(&watch), "idle");
        watch.event(train("app", "landing", 60));
        watch.answer(answer("app", "verifying", 50));
        assert_eq!(at(&watch), "landing");
        assert!(!watch.event(train("app", "verifying", 55)));
        assert_eq!(at(&watch), "landing");
    }

    #[test]
    fn the_answer_knows_of_a_train_that_stopped_without_saying_so() {
        let mut watch = TrainWatch::default();
        watch.answer(answer("app", "verifying", 10));
        watch.answer(answer("app", "idle", 10));
        assert_eq!(at(&watch), "idle");
    }

    #[test]
    fn a_batch_counts_what_was_held() {
        let out = |ok| WorktreeMergeBatchOutcome {
            ok,
            ..Default::default()
        };
        assert_eq!(
            batch_sentence(&[out(true)], "main"),
            ("Landed 1 worktree into main.".into(), true)
        );
        let mixed = batch_sentence(&[out(true), out(false), out(true)], "main");
        assert_eq!(
            mixed,
            ("Land Queue: 2 landed, 1 held/failed.".into(), false)
        );
        assert_eq!(outcome_telemetry(&out(true)), None);
        let seen = WorktreeMergeBatchOutcome {
            bisection_steps: 2,
            bisection_depth: 1,
            ..out(false)
        };
        assert!(outcome_telemetry(&seen).unwrap().contains("bisect 2 (d1)"));
    }

    #[test]
    fn sparse_paths_are_read_from_a_list() {
        assert_eq!(sparse_paths(" , "), None);
        assert_eq!(
            sparse_paths("src/a, b ,"),
            Some(vec!["src/a".into(), "b".into()])
        );
    }
}
