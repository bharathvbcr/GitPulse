// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::Arc;

use gpui::TestAppContext;
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::SurfaceEvent;

use super::model::tests::turn;
use super::CheckpointsView;
use crate::backend::{Host, Scripted};
use crate::wire::*;

fn host() -> Arc<Scripted> {
    let host = Scripted::new();
    let list = TurnCheckpointList {
        entries: vec![turn("t2", "Second"), turn("t1", "First")],
        total: 2,
        ..Default::default()
    };
    let diff = TurnCheckpointDiff {
        patch: "diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -1 +1 @@\n-x\n+y\n".into(),
        ..Default::default()
    };
    let on = TurnCheckpointSettingsView {
        enabled: true,
        supported: true,
        ..Default::default()
    };
    host.on("list_turn_checkpoints", list)
        .on("turn_checkpoint_settings", on)
        .on("diff_turn_checkpoint", diff);
    host
}

fn show<'a>(
    host: &Arc<Scripted>,
    cx: &'a mut TestAppContext,
) -> Ui<'a, CheckpointsView, SurfaceEvent> {
    let host = Host::scripted(host, "/r");
    open(super::bind_keys, cx, |window, cx| {
        CheckpointsView::new(host, window, cx)
    })
}

fn refuse(host: &Scripted, why: RestoreRefused) {
    host.on(
        "restore_turn_checkpoint",
        Err::<TurnCheckpointRestore, _>(why),
    );
}

#[gpui::test]
fn a_turn_is_compared_with_the_one_before_it(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = show(&host, cx);
    ui.click("checkpoint-0");
    assert_eq!(host.calls("diff_turn_checkpoint")[0]["against"], "t1");
    assert!(ui.has("checkpoint-file-0"));
    ui.click("checkpoint-head");
    assert!(host.calls("diff_turn_checkpoint")[1]["against"].is_null());
    ui.click("checkpoints-back");
    ui.click("checkpoint-1");
    // The oldest has none before it, so there is nothing to choose.
    assert!(!ui.has("checkpoint-head"));
    ui.keys("escape");
    assert!(ui.has("checkpoint-0"));
}

#[gpui::test]
fn only_a_dirty_tree_leads_to_overwriting(cx: &mut TestAppContext) {
    let host = host();
    refuse(
        &host,
        RestoreRefused::RestoreWouldOverwrite("uncommitted changes".into()),
    );
    let mut ui = show(&host, cx);
    ui.click("checkpoint-0");
    ui.click("checkpoint-restore");
    assert!(host.calls("restore_turn_checkpoint").is_empty());
    ui.click("dialog-confirm");
    assert_eq!(host.calls("restore_turn_checkpoint")[0]["force"], false);
    assert!(ui.has("dialog"));
    let done = TurnCheckpointRestore {
        op_snapshot_ref: "refs/gitpulse/ops/1".into(),
        ..Default::default()
    };
    host.on("restore_turn_checkpoint", Ok::<_, RestoreRefused>(done));
    ui.click("dialog-confirm");
    assert_eq!(host.calls("restore_turn_checkpoint")[1]["force"], true);
    assert!(ui.has("checkpoint-restored") && !ui.has("dialog"));
    assert!(ui
        .events()
        .contains(&SurfaceEvent::RepositoryChanged("/r".into())));
}

#[gpui::test]
fn the_same_words_without_the_kind_offer_nothing(cx: &mut TestAppContext) {
    let host = host();
    refuse(
        &host,
        RestoreRefused::Other("working tree has uncommitted changes; pass force=true".into()),
    );
    let mut ui = show(&host, cx);
    ui.click("checkpoint-0");
    ui.click("checkpoint-restore");
    ui.click("dialog-confirm");
    assert!(ui.has("checkpoint-problem") && !ui.has("dialog"));
    assert_eq!(host.calls("restore_turn_checkpoint").len(), 1);
}

#[gpui::test]
fn off_empty_and_failed_are_three_things(cx: &mut TestAppContext) {
    let host = host();
    host.on("list_turn_checkpoints", TurnCheckpointList::default())
        .on(
            "turn_checkpoint_settings",
            TurnCheckpointSettingsView {
                supported: true,
                ..Default::default()
            },
        )
        .on(
            "turn_checkpoint_settings_save",
            TurnCheckpointSettingsView {
                enabled: true,
                supported: true,
                ..Default::default()
            },
        );
    let mut ui = show(&host, cx);
    assert!(ui.has("checkpoints-off"));
    ui.click("checkpoints-enable");
    assert!(ui.has("checkpoints-empty") && !ui.has("checkpoints-off"));
    host.fail("list_turn_checkpoints", "no such folder");
    ui.click("checkpoints-refresh");
    assert!(ui.has("checkpoints-failed"));
}
