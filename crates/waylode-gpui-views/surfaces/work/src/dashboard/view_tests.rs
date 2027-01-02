// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::Arc;
use std::time::Duration;

use gpui::TestAppContext;
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::{Destination, SurfaceEvent};

use super::load::tests::{github, snapshot};
use super::projection::tests::{parked, pr, run, worktree};
use super::DashboardView;
use crate::backend::{Host, Scripted};
use crate::wire::*;

fn work() -> WorkSnapshot {
    let mut all = snapshot();
    let lane = WorktreeInfo {
        dirty_files: Some(3),
        ..worktree("/repo/.claude/worktrees/x", Some("feat"))
    };
    let main = WorktreeInfo {
        is_main: true,
        ..worktree("/repo", Some("main"))
    };
    all.tasks = FacetResult::ok(TaskView::default());
    all.worktrees = FacetResult::ok(vec![main, lane.clone()]);
    let ops = all.operations.value.as_mut().unwrap();
    ops.by_path.insert(lane.path, Some(parked()));
    all
}

fn host() -> Arc<Scripted> {
    let host = Scripted::new();
    let branch = BranchInfo {
        name: "main".into(),
        is_current: true,
        upstream: Some("origin/main".into()),
        ahead_count: 2,
        tip_commit_id: "abc".into(),
        last_commit_timestamp: 1000,
        ..Default::default()
    };
    let status = FileStatus {
        path: "a.rs".into(),
        is_staged: true,
        ..Default::default()
    };
    let hub = GitHubContext {
        pull_requests: vec![
            pr(7, "feat"),
            PullRequestInfo {
                url: "https://x/8".into(),
                ci_status: "failure".into(),
                ..pr(8, "other")
            },
        ],
        workflow_runs: vec![run(70, "feat")],
        ..github()
    };
    let task = TaskCard {
        id: "t1".into(),
        title: "Ship it".into(),
        ..Default::default()
    };
    let registered = RegisteredRepository {
        id: "r1".into(),
        identity_key: "local:/repo/.git".into(),
        ..Default::default()
    };
    host.on("work_snapshot", work())
        .on("github_context", hub)
        .on("list_branches", [branch])
        .on("status", [status])
        .on("repo_operation", None::<RepoOperation>)
        .on("agents_now", AgentsNow::default())
        .on("list_repositories", TaskPage::whole(vec![registered]))
        .on("list_tasks", TaskPage::<TaskCard>::whole(vec![]))
        .then("list_tasks", TaskPage::<TaskCard>::whole(vec![]))
        .then("list_tasks", TaskPage::<TaskCard>::whole(vec![]))
        .then("list_tasks", TaskPage::whole(vec![task]))
        .on("git_identity", GitIdentity::default());
    host
}

type Page<'a> = Ui<'a, DashboardView, SurfaceEvent>;

fn show<'a>(host: &Arc<Scripted>, cx: &'a mut TestAppContext) -> Page<'a> {
    let host = Host::scripted(host, "/repo");
    open(
        |_| {},
        cx,
        |window, cx| DashboardView::new(host, window, cx),
    )
}

/// Twice: the first time the list has not measured all that lies between.
fn reveal(ui: &mut Page, block: &'static str) {
    for _ in 0..2 {
        ui.update(|view, _, cx| {
            view.show(block);
            cx.notify();
        });
        ui.settle();
    }
}

fn counts(ui: &mut Page) -> Vec<Option<usize>> {
    ui.read(|view, _| {
        let of = |list: Option<usize>| list;
        vec![
            of(view.ranked.pull_requests.as_ref().map(Vec::len)),
            of(view.ranked.issues.as_ref().map(Vec::len)),
            of(view.branches.value().map(Vec::len)),
        ]
    })
}

#[gpui::test]
fn the_cards_lead_to_what_they_name(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = show(&host, cx);
    assert_eq!(counts(&mut ui), [Some(2), Some(0), Some(1)]);
    reveal(&mut ui, "cards");
    // The one with failing checks comes first.
    ui.click("card-row-pull-requests-0");
    assert_eq!(
        ui.last_event(),
        Some(SurfaceEvent::OpenUrl("https://x/8".into()))
    );
    ui.click("card-door-pull-requests");
    let remote = Destination::View {
        view: "work",
        section: Some("remote"),
    };
    assert_eq!(ui.last_event(), Some(SurfaceEvent::Go(remote)));
}

#[gpui::test]
fn a_source_that_failed_leaves_the_others(cx: &mut TestAppContext) {
    let host = host();
    host.fail("github_context", "offline")
        .fail("list_branches", "no git")
        .fail("list_repositories", "locked");
    let mut ui = show(&host, cx);
    assert_eq!(counts(&mut ui), [None, None, None]);
    reveal(&mut ui, "cards");
    assert!(ui.has("card-notice-pull-requests") && ui.has("card-notice-issues"));
    ui.read(|view, _| {
        assert!(view.tasks.error().unwrap().contains("locked"));
        assert!(view
            .projection
            .as_ref()
            .unwrap()
            .sources
            .summary()
            .contains("github (offline)"));
    });
    reveal(&mut ui, "flight");
    assert!(ui.has("work-incomplete"));
}

#[gpui::test]
fn the_folder_that_is_open_says_how_it_stands(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = show(&host, cx);
    ui.click("here-staged");
    let want = Destination::Diff {
        repo: "/repo".into(),
        commit: None,
        path: None,
        staged: true,
    };
    assert_eq!(ui.last_event(), Some(SurfaceEvent::Go(want)));
    assert!(!ui.has("here-parked") && ui.has("here-review"));

    // A failed read after a good one is stale, and not a clean tree.
    host.fail("status", "index is locked")
        .fail("repo_operation", "no answer");
    ui.click("work-refresh");
    assert!(ui.has("here-status-stale") && ui.has("here-parked") && ui.has("here-resolve"));
}

#[gpui::test]
fn a_status_that_was_never_read_is_unavailable(cx: &mut TestAppContext) {
    let host = host();
    host.fail("status", "index is locked");
    let mut ui = show(&host, cx);
    assert!(ui.has("here-status-error") && !ui.has("here-review"));
    host.on("status", Vec::<FileStatus>::new());
    ui.click("here-again");
    assert!(!ui.has("here-status-error"));
}

#[gpui::test]
fn show_blocked_opens_exactly_the_blocked_rows(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = show(&host, cx);
    reveal(&mut ui, "flight");
    ui.click("work-show-blocked");
    assert!(!ui.has("work-show-blocked"));
    ui.read(|view, _| assert_eq!(view.visible, [0]));
    reveal(&mut ui, "rows");
    ui.click("work-parked-0");
    let lane = "/repo/.claude/worktrees/x";
    assert_eq!(
        ui.last_event(),
        Some(SurfaceEvent::Go(Destination::Repository(lane.into())))
    );
    ui.click("work-dirty-0");
    let want = Destination::Diff {
        repo: lane.into(),
        commit: None,
        path: None,
        staged: false,
    };
    assert_eq!(ui.last_event(), Some(SurfaceEvent::Go(want)));
    ui.click("work-pr-0-7");
    let want = Destination::PullRequest {
        repo: "/repo".into(),
        number: 7,
    };
    assert_eq!(ui.last_event(), Some(SurfaceEvent::Go(want)));
}

#[gpui::test]
fn a_filter_that_hides_all_is_not_an_empty_repository(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = show(&host, cx);
    reveal(&mut ui, "flight");
    ui.click("work-toggle");
    reveal(&mut ui, "filters");
    ui.click("work-filter");
    ui.type_text("nowhere");
    reveal(&mut ui, "none");
    assert!(ui.has("work-no-match") && !ui.has("work-nothing"));
    ui.click("work-no-match-clear");
    ui.read(|view, _| assert_eq!(view.visible.len(), 3));
}

#[gpui::test]
fn overlapping_files_are_said_and_a_failed_check_is_no_all_clear(cx: &mut TestAppContext) {
    let host = host();
    let mut all = work();
    all.collisions = FacetResult::ok(CollisionRisk {
        ok: false,
        error: "one worktree failed".into(),
        overlapping_files: 1,
        worktrees_involved: 2,
        items: vec![CollisionItem {
            path: "a.rs".into(),
            ..Default::default()
        }],
        shared_worktrees: vec![SharedWorktree {
            path: "/repo".into(),
            ..Default::default()
        }],
        ..Default::default()
    });
    host.on("work_snapshot", all);
    let mut ui = show(&host, cx);
    for id in [
        "collisions-failed",
        "collisions-shared",
        "collisions-overlap",
    ] {
        assert!(ui.has(id), "{id}");
    }
}

#[gpui::test]
fn a_linked_worktree_reads_the_tasks_of_its_repository(cx: &mut TestAppContext) {
    let host = host();
    let scripted = Host::scripted(&host, "/repo/.claude/worktrees/x");
    let mut ui: Page = open(
        |_| {},
        cx,
        |window, cx| DashboardView::new(scripted, window, cx),
    );
    ui.settle();
    ui.read(|view, _| {
        assert!(view.tasks.value().is_some_and(|read| read.open.registered));
        assert_eq!(view.ranked.tasks[0].id, "t1");
    });
}

#[gpui::test]
fn closing_while_it_reads_is_quiet(cx: &mut TestAppContext) {
    let host = host();
    let ui = show(&host, cx);
    ui.cx.executor().advance_clock(Duration::from_secs(70));
    ui.cx.update(|window, _| window.remove_window());
    ui.cx.executor().advance_clock(Duration::from_secs(70));
}

#[gpui::test]
fn what_is_recorded_for_a_checkout_is_shown(cx: &mut TestAppContext) {
    use crate::provenance::badge::tests::{checked, fresh};
    let host = host();
    let mut work = work();
    let trees = work.worktrees.value.as_mut().unwrap();
    (trees[0].head, trees[1].head) = ("h0".into(), "h1".into());
    host.on("work_snapshot", work).on(
        "provenance_freshness_batch",
        [checked("failed", None), fresh()],
    );
    let mut ui = show(&host, cx);
    assert_eq!(host.calls("provenance_freshness_batch").len(), 1);
    reveal(&mut ui, "flight");
    ui.click("work-toggle");
    let shown = ui.read(|view, _| {
        let kind = |head| {
            view.freshness
                .get(head)
                .map(|row| crate::provenance::badge::freshness_badge(row).kind)
        };
        (
            kind("h0"),
            kind("h1"),
            view.freshness.consumer("worktrees").error,
        )
    });
    use crate::provenance::badge::Kind;
    assert_eq!(shown, (Some(Kind::Failed), Some(Kind::Unverified), None));
    reveal(&mut ui, "filters");
    ui.click("work-filter");
    ui.type_text("main");
    reveal(&mut ui, "rows");
    let chips = (0..4)
        .filter(|at| ui.has(&format!("freshness-row-{at}")))
        .count();
    assert_eq!(chips, 1, "a commit with nothing recorded gets none");
}
