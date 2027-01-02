// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::Arc;

use gpui::TestAppContext;
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::SurfaceEvent;

use crate::backend::{Host, Scripted};
use crate::wire::*;
use crate::{bind_keys, Section, WorkView};

fn show<'a>(
    host: &Arc<Scripted>,
    section: Section,
    cx: &'a mut TestAppContext,
) -> Ui<'a, WorkView, SurfaceEvent> {
    let host = Host::scripted(host, "/r");
    open(bind_keys, cx, |window, cx| {
        WorkView::new(host, section, window, cx)
    })
}

#[gpui::test]
fn every_part_opens_and_says_when_it_cannot_be_read(cx: &mut TestAppContext) {
    let host = Scripted::new();
    let mut ui = show(&host, Section::Cleanup, cx);
    assert!(
        host.order().is_empty(),
        "a part that was not opened reads nothing"
    );
    for section in Section::ALL {
        ui.update(|view, window, cx| view.open(section, window, cx));
        ui.settle();
        assert_eq!(ui.read(|view, _| view.section()), section);
    }
    assert!(!host.order().is_empty());
}

#[gpui::test]
fn the_tabs_and_the_dashboard_lead_to_the_parts(cx: &mut TestAppContext) {
    let host = Scripted::new();
    let mut ui = show(&host, Section::Dashboard, cx);
    ui.click("work-conflicts");
    assert_eq!(ui.read(|view, _| view.section()), Section::Conflicts);
    ui.click("section-checkpoints");
    assert!(ui.has("checkpoints-failed"));
}

#[gpui::test]
fn a_change_in_one_part_is_read_by_the_others(cx: &mut TestAppContext) {
    let host = Scripted::new();
    let candidate = BranchCleanupCandidate {
        name: "a".into(),
        tip_commit_id: "1".into(),
        ..Default::default()
    };
    let plan = BranchCleanupPlan {
        total_local_branches: 1,
        candidates: vec![candidate],
        ..Default::default()
    };
    host.on("branch_cleanup_plan", plan)
        .on("delete_branch", Guarded::allowed(()))
        .on("list_turn_checkpoints", TurnCheckpointList::default());
    let mut ui = show(&host, Section::Checkpoints, cx);
    ui.click("section-cleanup");
    ui.click("cleanup-scan-branches");
    ui.click("cleanup-delete-branches");
    let before = host.calls("list_turn_checkpoints").len();
    ui.click("dialog-confirm");
    assert_eq!(host.calls("list_turn_checkpoints").len(), before + 1);
    assert!(ui
        .events()
        .contains(&SurfaceEvent::RepositoryChanged("/r".into())));
}
