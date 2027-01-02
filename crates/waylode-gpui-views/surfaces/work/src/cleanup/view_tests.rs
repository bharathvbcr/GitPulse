// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::Arc;

use gpui::TestAppContext;
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::SurfaceEvent;

use super::CleanupView;
use crate::backend::{Host, Scripted};
use crate::wire::*;

fn branch(name: &str) -> BranchCleanupCandidate {
    BranchCleanupCandidate {
        name: name.into(),
        tip_commit_id: format!("{name}-tip"),
        ..Default::default()
    }
}

fn plan(names: &[&str]) -> BranchCleanupPlan {
    BranchCleanupPlan {
        total_local_branches: names.len() + 1,
        protected_branches: 1,
        candidates: names.iter().map(|name| branch(name)).collect(),
        ..Default::default()
    }
}

fn show<'a>(host: &Arc<Scripted>, cx: &'a mut TestAppContext) -> Ui<'a, CleanupView, SurfaceEvent> {
    let host = Host::scripted(host, "/r");
    open(|_| {}, cx, |window, cx| CleanupView::new(host, window, cx))
}

#[gpui::test]
fn nothing_is_scanned_before_it_is_asked_for(cx: &mut TestAppContext) {
    let host = Scripted::new();
    host.fail("branch_cleanup_plan", "git is not here");
    let mut ui = show(&host, cx);
    assert!(host.order().is_empty() && !ui.has("cleanup-delete-branches"));
    ui.click("cleanup-scan-branches");
    assert!(ui.has("cleanup-notice") && !ui.has("cleanup-delete-branches"));
}

#[gpui::test]
fn deleting_asks_once_and_can_be_undone(cx: &mut TestAppContext) {
    let host = Scripted::new();
    host.on("branch_cleanup_plan", plan(&["a", "b"]))
        .then("branch_cleanup_plan", plan(&["b"]))
        .on("delete_branch", Guarded::allowed(()))
        .on("create_branch", Guarded::allowed(()));
    let mut ui = show(&host, cx);
    ui.click("cleanup-scan-branches");
    ui.click("cleanup-branch-1");
    ui.click("cleanup-delete-branches");
    assert!(ui.has("dialog") && host.calls("delete_branch").is_empty());
    ui.click("dialog-cancel");
    assert!(host.calls("delete_branch").is_empty());
    ui.click("cleanup-delete-branches");
    ui.click("dialog-confirm");
    let calls = host.calls("delete_branch");
    assert_eq!((calls.len(), &calls[0]["branch_name"]), (1, &"a".into()));
    assert!(ui
        .events()
        .contains(&SurfaceEvent::RepositoryChanged("/r".into())));
    ui.click("cleanup-undo");
    assert_eq!(host.calls("create_branch")[0]["start_point"], "a-tip");
    assert!(!ui.has("cleanup-undo"));
}

#[gpui::test]
fn a_plan_that_does_not_add_up_deletes_nothing(cx: &mut TestAppContext) {
    let host = Scripted::new();
    host.on(
        "branch_cleanup_plan",
        BranchCleanupPlan {
            total_local_branches: 9,
            ..plan(&["a"])
        },
    );
    let mut ui = show(&host, cx);
    ui.click("cleanup-scan-branches");
    assert!(ui.has("cleanup-branches-odd"));
    ui.click("cleanup-delete-branches");
    assert!(!ui.has("dialog"));
}

#[gpui::test]
fn no_tag_is_chosen_for_the_person(cx: &mut TestAppContext) {
    let host = Scripted::new();
    let tag = |name: &str| TagCleanupEntry {
        name: name.into(),
        ..Default::default()
    };
    let tags = TagCleanupPlan {
        compared_to: Some("main".into()),
        total_tags: 3,
        retained_count: 1,
        deletable_count: 2,
        retained: vec![tag("keep")],
        candidates: vec![tag("v1"), tag("v2")],
        ..Default::default()
    };
    host.on("tag_cleanup_plan", tags)
        .on("delete_tag", Guarded::allowed(()));
    let mut ui = show(&host, cx);
    ui.click("cleanup-scan-tags");
    ui.update(|view, _, cx| {
        view.show_end();
        cx.notify();
    });
    ui.settle();
    ui.click("cleanup-delete-tags");
    assert!(!ui.has("dialog"));
    ui.click("cleanup-tag-1");
    ui.click("cleanup-delete-tags");
    ui.click("dialog-confirm");
    let calls = host.calls("delete_tag");
    assert_eq!((calls.len(), &calls[0]["tag_name"]), (1, &"v2".into()));
}
