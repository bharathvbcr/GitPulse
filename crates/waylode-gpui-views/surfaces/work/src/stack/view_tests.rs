// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::Arc;

use gpui::TestAppContext;
use serde_json::json;
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::{Destination, SurfaceEvent};

use super::tree::tests::{branch, node};
use super::StackView;
use crate::backend::{Host, Scripted};
use crate::restack::tests::plan;
use crate::wire::*;

fn host() -> Arc<Scripted> {
    let host = Scripted::new();
    let stack = StackHierarchyPayload {
        nodes: vec![
            node("main", None, &["feat-a"]),
            node("feat-a", Some("main"), &["feat-b"]),
            node("feat-b", Some("feat-a"), &[]),
        ],
        default_branch: "main".into(),
        ..Default::default()
    };
    let current = BranchInfo {
        is_current: true,
        ..branch("main")
    };
    let pr = PullRequestInfo {
        number: 7,
        state: "OPEN".into(),
        head_ref: "feat-a".into(),
        base_ref: "main".into(),
        ..Default::default()
    };
    let context = GitHubContext {
        available: true,
        owner: "o".into(),
        repo: "r".into(),
        pull_requests: vec![pr],
        ..Default::default()
    };
    let target = GitHubWriteTarget {
        repository: "o/r".into(),
        apart_from_origin: false,
    };
    host.on("restack_unavailable", None::<String>)
        .on("stack_hierarchy", stack)
        .on(
            "list_branches",
            [current, branch("feat-a"), branch("feat-b"), branch("lost")],
        )
        .on("github_write_target", target)
        .on("github_context", context);
    host
}

fn show<'a>(host: &Arc<Scripted>, cx: &'a mut TestAppContext) -> Ui<'a, StackView, SurfaceEvent> {
    let host = Host::scripted(host, "/r");
    open(|_| {}, cx, |window, cx| StackView::new(host, window, cx))
}

#[gpui::test]
fn the_tree_is_drawn_with_its_pull_request(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = show(&host, cx);
    for id in [
        "stack-row-main",
        "stack-row-feat-a",
        "stack-row-feat-b",
        "stack-unplaced-lost",
    ] {
        assert!(ui.has(id), "{id}");
    }
    assert!(!ui.has("stack-checkout-main") && !ui.has("stack-restack-main"));
    ui.click("stack-pr-feat-a");
    let want = Destination::PullRequest {
        repo: "/r".into(),
        number: 7,
    };
    assert_eq!(ui.last_event(), Some(SurfaceEvent::Go(want)));
}

#[gpui::test]
fn a_failed_read_is_not_an_empty_stack(cx: &mut TestAppContext) {
    let host = host();
    host.fail("stack_hierarchy", "git is not here");
    let mut ui = show(&host, cx);
    assert!(ui.has("stack-failed") && !ui.has("stack-empty"));
    host.on("stack_hierarchy", StackHierarchyPayload::default());
    ui.click("stack-retry");
    assert!(ui.has("stack-empty") && !ui.has("stack-failed"));
}

#[gpui::test]
fn a_restack_shows_its_plan_and_then_does_exactly_that(cx: &mut TestAppContext) {
    let host = host();
    host.on(
        "plan_restack",
        [plan("feat-a", "main"), plan("feat-b", "feat-a")],
    );
    host.on(
        "restack",
        Guarded::allowed(json!({"branch": "feat-a", "onto": "main"})),
    );
    let mut ui = show(&host, cx);
    ui.click("stack-restack-feat-a");
    assert!(ui.has("dialog") && host.calls("restack").is_empty());
    ui.click("dialog-cancel");
    assert!(host.calls("restack").is_empty());
    ui.click("stack-restack-feat-a");
    ui.click("dialog-confirm");
    let calls = host.calls("restack");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0]["agreed"]["moves"][0]["old_tip"], "feat-a-tip");
    assert!(matches!(
        ui.events().last(),
        Some(SurfaceEvent::RepositoryChanged(_))
    ));
}

#[gpui::test]
fn a_restack_that_stops_says_so_and_reads_the_tree_again(cx: &mut TestAppContext) {
    let host = host();
    host.on("plan_restack", [plan("feat-a", "main")])
        .fail("restack", "moved meanwhile");
    let mut ui = show(&host, cx);
    let before = host.calls("stack_hierarchy").len();
    ui.click("stack-restack-feat-a");
    ui.click("dialog-confirm");
    assert!(ui.has("stack-problem"));
    assert_eq!(host.calls("stack_hierarchy").len(), before + 1);
}

#[gpui::test]
fn a_proposal_goes_through_the_plan_too(cx: &mut TestAppContext) {
    let host = host();
    host.on("plan_restack", Vec::<StackRestackPlan>::new());
    let mut ui = show(&host, cx);
    ui.click("stack-restack-onto");
    ui.type_text("feat-b main");
    ui.keys("enter");
    assert!(ui.has("dialog-problem") && host.calls("plan_restack").is_empty());
    for _ in 0..4 {
        ui.keys("backspace");
    }
    ui.type_text("onto main");
    ui.keys("enter");
    let calls = host.calls("plan_restack");
    assert_eq!(calls.len(), 1);
    assert_eq!(
        (&calls[0]["branch"], &calls[0]["onto"]),
        (&json!("feat-b"), &json!("main"))
    );
}

#[gpui::test]
fn nothing_is_restacked_where_git_cannot(cx: &mut TestAppContext) {
    let host = host();
    host.on("restack_unavailable", Some("Git 2.44 or later is needed"));
    let mut ui = show(&host, cx);
    assert!(ui.has("stack-restack-unavailable"));
    ui.click("stack-restack-feat-a");
    assert!(host.calls("plan_restack").is_empty());
}

#[gpui::test]
fn a_sync_sends_nothing_without_a_confirmed_repository(cx: &mut TestAppContext) {
    let host = host();
    host.fail("github_write_target", "no remote");
    let current = BranchInfo {
        is_current: true,
        ..branch("feat-b")
    };
    host.on("list_branches", [branch("main"), branch("feat-a"), current]);
    let mut ui = show(&host, cx);
    ui.click("stack-submit");
    ui.update(|view, _, cx| {
        view.show_end();
        cx.notify();
    });
    ui.click("stack-submit-execute");
    assert!(ui.has("stack-submit-problem"));
    assert!(host.calls("push").is_empty() && host.calls("github_pr_action").is_empty());
}
