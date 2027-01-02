// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The parts that stand on their own: patch, turns, history, images, review.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;

use gpui::{App, Modifiers, MouseButton, TestAppContext};
use serde_json::{json, Value};
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::{MemoryPrefs, SurfaceEvent};

use super::history::{self, History, HistoryEvent};
use super::images::{Comparison, ImageDiff, ReadAgain};
use super::patch::{FileState, Patch, PatchEvent, PatchView};
use super::review::{AiReviewPanel, ReviewEvent};
use super::turns::Turns;
use crate::memory::MemoryBackend;
use crate::model::review_comments::Side;
use crate::model::unified_patch::split_unified_patch;
use crate::reads::{ImageSide, Picture};
use crate::wire::{
    AiGeneration, AiReadiness, AiReview, AiReviewAnchor, AiReviewFinding, CommitGraphPayload,
    RestoreAnswer, TurnCheckpointDiff, TurnCheckpointList, TurnCheckpointRestore,
    TurnCheckpointSettingsView, TurnCheckpointSummary, VisualCommitRow,
};

const PATCH: &str = "diff --git a/a.rs b/a.rs\n--- a/a.rs\n+++ b/a.rs\n@@ -1,3 +1,4 @@\n one\n-two\n+two!\n+three\n four\ndiff --git a/b.rs b/b.rs\n--- a/b.rs\n+++ b/b.rs\n@@ -1 +1 @@\n-x\n+y\n";

fn no_keys(_: &mut App) {}

fn backend() -> Arc<MemoryBackend> {
    let backend = Arc::new(MemoryBackend::new());
    backend.answer("syntax_highlight", Value::Null, json!([]));
    backend
}

fn patch<'a>(patch: Patch, cx: &'a mut TestAppContext) -> Ui<'a, PatchView, PatchEvent> {
    let backend = backend();
    open(no_keys, cx, move |window, cx| {
        let mut view = PatchView::new(backend, MemoryPrefs::shared(), window, cx);
        view.set_patch(patch, cx);
        view
    })
}

fn commentable() -> Patch {
    Patch {
        text: PATCH.into(),
        comment_scope: Some("pr:1".into()),
        ..Patch::default()
    }
}

#[gpui::test]
fn a_patch_folds_filters_and_takes_a_comment(cx: &mut TestAppContext) {
    let more = PATCH.replace("a.rs", "c.rs").replace("b.rs", "d.rs");
    let mut ui = patch(
        Patch {
            text: format!("{PATCH}{more}{}", PATCH.replace(".rs", ".ts")),
            ..commentable()
        },
        cx,
    );
    assert!(ui.has("patch-line-0-0-2") && ui.has("patch-line-1-0-0"));
    ui.click("patch-file-0");
    assert!(!ui.has("patch-line-0-0-2"));
    ui.click("patch-file-0");
    ui.click("patch-filter");
    ui.type_text("b.rs");
    assert!(!ui.has("patch-file-0") && ui.has("patch-file-1"));
    ui.keys("secondary-a backspace");
    assert!(ui.has("patch-file-0"));

    ui.click("patch-comment-0-0-2");
    ui.click("patch-add");
    assert!(ui.events().is_empty());
    ui.click("patch-note");
    ui.type_text("why?");
    ui.click("patch-add");
    let Some(PatchEvent::Comment(comment)) = ui.last_event() else {
        panic!("no comment was made");
    };
    assert_eq!(
        (comment.file_path.as_str(), comment.start_line, comment.side),
        ("a.rs", 2, Side::New)
    );
    assert_eq!(comment.note, "why?");
    assert!(!ui.has("patch-composer"));
    assert_eq!(ui.events().len(), 1);
}

#[gpui::test]
fn a_drag_makes_a_range_and_a_draft_is_kept(cx: &mut TestAppContext) {
    let mut ui = patch(commentable(), cx);
    let at = |ui: &mut Ui<PatchView, PatchEvent>, name: &'static str| {
        ui.cx.debug_bounds(name).expect("a button").center()
    };
    let from = at(&mut ui, "patch-comment-0-0-2");
    let to = at(&mut ui, "patch-comment-0-0-3");
    let none = Modifiers::default();
    ui.cx.simulate_mouse_down(from, MouseButton::Left, none);
    ui.cx.simulate_mouse_move(to, MouseButton::Left, none);
    ui.cx.simulate_mouse_up(to, MouseButton::Left, none);
    ui.settle();
    assert!(ui.has("patch-composer"));
    ui.click("patch-note");
    ui.type_text("both");
    ui.keys("secondary-enter");
    let Some(PatchEvent::Comment(comment)) = ui.last_event() else {
        panic!("no comment was made");
    };
    assert_eq!((comment.start_line, comment.end_line), (2, 3));
    assert_eq!(comment.snippet, "+ two!\n+ three");
}

#[gpui::test]
fn without_a_scope_a_patch_takes_no_comment(cx: &mut TestAppContext) {
    let mut ui = patch(
        Patch {
            comment_scope: None,
            truncated: true,
            redacted: true,
            ..commentable()
        },
        cx,
    );
    assert!(ui.has("patch-line-0-0-2") && !ui.has("patch-comment-0-0-2"));
    assert!(ui.has("patch-truncated") && ui.has("patch-redacted"));
    ui.update(|view, _, cx| view.set_patch(Patch::default(), cx));
    assert!(ui.has("patch-empty"));
}

#[gpui::test]
fn a_file_without_its_diff_is_asked_for(cx: &mut TestAppContext) {
    let mut ui = patch(
        Patch {
            files: Some(split_unified_patch(PATCH)),
            ..commentable()
        },
        cx,
    );
    ui.update(|view, _, cx| {
        let missing = FileState {
            missing: true,
            error: Some("too many requests".into()),
            ..FileState::default()
        };
        view.set_file_states([("a.rs".to_string(), missing)].into(), cx);
        view.set_viewed(HashSet::new(), HashSet::new(), cx);
    });
    ui.click("patch-load-0");
    assert_eq!(ui.last_event(), Some(PatchEvent::Load("a.rs".into())));
    ui.click("patch-viewed-1");
    assert_eq!(
        ui.last_event(),
        Some(PatchEvent::Viewed {
            path: "b.rs".into(),
            on: true
        })
    );
}

#[gpui::test]
fn a_long_file_is_drawn_in_steps(cx: &mut TestAppContext) {
    let lines: String = (0..900).map(|n| format!("+l{n}\n")).collect();
    let text = format!("diff --git a/a b/a\n--- a/a\n+++ b/a\n@@ -0,0 +1,900 @@\n{lines}");
    let mut ui = patch(
        Patch {
            text,
            ..Patch::default()
        },
        cx,
    );
    assert!(ui.has("patch-line-0-0-0") && !ui.has("patch-line-0-0-300"));
    // A list scrolls no further than it has measured.
    for _ in 0..40 {
        if ui.has("patch-more-0") {
            break;
        }
        ui.scroll("patch", -2_000.);
    }
    assert!(ui.has("patch-more-0") && !ui.has("patch-line-0-0-400"));
    ui.click("patch-more-0");
    assert!(ui.has("patch-line-0-0-400"));
}

fn turn(id: &str, parent: Option<&str>) -> TurnCheckpointSummary {
    TurnCheckpointSummary {
        id: id.into(),
        ref_name: format!("refs/turns/{id}"),
        commit: format!("{id}{id}{id}{id}"),
        parent: parent.map(str::to_string),
        label: format!("Turn {id}"),
        ..TurnCheckpointSummary::default()
    }
}

fn with_turns() -> Arc<MemoryBackend> {
    let backend = backend();
    let diff = |id: &str| TurnCheckpointDiff {
        id: id.into(),
        patch: PATCH.into(),
        ..TurnCheckpointDiff::default()
    };
    backend
        .answer(
            "list_turn_checkpoints",
            Value::Null,
            TurnCheckpointList {
                entries: vec![turn("t2", Some("p")), turn("t1", Some("p"))],
                total: 2,
                ..TurnCheckpointList::default()
            },
        )
        .answer(
            "turn_checkpoint_settings",
            Value::Null,
            TurnCheckpointSettingsView {
                enabled: true,
                supported: true,
                ..TurnCheckpointSettingsView::default()
            },
        )
        .answer("diff_turn_checkpoint", Value::Null, diff("t2"));
    backend
}

fn turns<'a>(
    backend: &Arc<MemoryBackend>,
    cx: &'a mut TestAppContext,
) -> Ui<'a, Turns, SurfaceEvent> {
    let backend = backend.clone();
    open(no_keys, cx, move |window, cx| {
        Turns::new(backend, MemoryPrefs::shared(), "/r".into(), window, cx)
    })
}

#[gpui::test]
fn a_turn_is_restored_after_a_yes_and_overwrites_after_a_second(cx: &mut TestAppContext) {
    let backend = with_turns();
    backend.answer(
        "restore_turn_checkpoint",
        json!({"force": false}),
        RestoreAnswer::WouldOverwrite("there are uncommitted changes".into()),
    );
    let mut ui = turns(&backend, cx);
    ui.click("turn-row-0");
    let call = &backend.called("diff_turn_checkpoint")[0];
    assert_eq!(
        (&call["id"], &call["against"]),
        (&json!("t2"), &json!("t1"))
    );
    assert!(ui.has("patch-line-0-0-2"));
    ui.click("turn-base-head");
    let call = &backend.called("diff_turn_checkpoint")[1];
    assert_eq!(call["against"], Value::Null);

    ui.click("turn-restore");
    assert!(backend.called("restore_turn_checkpoint").is_empty());
    ui.click("turn-restore-cancel");
    ui.click("turn-restore");
    ui.click("turn-restore-confirm");
    assert!(ui.has("turn-restore-overwrite"));
    assert!(ui.events().is_empty());
    backend.answer(
        "restore_turn_checkpoint",
        json!({"force": true}),
        RestoreAnswer::Restored(TurnCheckpointRestore::default()),
    );
    ui.click("turn-restore-overwrite");
    let calls = backend.called("restore_turn_checkpoint");
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[1]["checkpoint_ref"], "refs/turns/t2");
    assert!(ui.has("turn-restored"));
    assert_eq!(
        ui.last_event(),
        Some(SurfaceEvent::RepositoryChanged("/r".into()))
    );
    ui.keys("escape");
    assert!(ui.has("turn-row-1"));
}

#[gpui::test]
fn a_restore_that_fails_says_why(cx: &mut TestAppContext) {
    let backend = with_turns();
    backend.fail("restore_turn_checkpoint", Value::Null, "the disk is full");
    let mut ui = turns(&backend, cx);
    ui.click("turn-row-0");
    ui.click("turn-restore");
    ui.click("turn-restore-confirm");
    assert!(ui.has("turn-restore-error") && !ui.has("turn-restored"));
    assert!(ui.events().is_empty());
}

#[gpui::test]
fn turns_that_cannot_be_read_are_not_called_none(cx: &mut TestAppContext) {
    let backend = with_turns();
    backend.fail("list_turn_checkpoints", Value::Null, "no");
    let mut ui = turns(&backend, cx);
    assert!(ui.has("turns-failed") && !ui.has("turns-none"));
    backend
        .answer(
            "list_turn_checkpoints",
            Value::Null,
            TurnCheckpointList::default(),
        )
        .answer(
            "turn_checkpoint_settings",
            Value::Null,
            TurnCheckpointSettingsView {
                supported: true,
                direct: true,
                ..TurnCheckpointSettingsView::default()
            },
        )
        .fail("turn_checkpoint_settings_save", Value::Null, "read only");
    ui.click("turns-retry");
    ui.click("turns-enable");
    assert!(ui.has("turns-enable-failed"));
    assert_eq!(
        backend.called("turn_checkpoint_settings_save")[0]["enabled"],
        true
    );
}

fn with_commits() -> Arc<MemoryBackend> {
    let backend = backend();
    let rows = (0..3).map(|at| VisualCommitRow {
        id: format!("{at}").repeat(40),
        summary: format!("Commit {at}"),
        parent_ids: if at < 2 {
            vec![format!("{}", at + 1).repeat(40)]
        } else {
            vec![]
        },
        ..VisualCommitRow::default()
    });
    backend.answer(
        "get_commit_graph",
        Value::Null,
        CommitGraphPayload {
            rows: rows.collect(),
            warnings: vec!["A ref could not be read".into()],
            ..CommitGraphPayload::default()
        },
    );
    backend
}

fn commits<'a>(
    backend: &Arc<MemoryBackend>,
    cx: &'a mut TestAppContext,
) -> Ui<'a, History, HistoryEvent> {
    let backend = backend.clone();
    open(history::bind_keys, cx, move |window, cx| {
        let mut view = History::new(backend, "/r".into(), window, cx);
        view.refresh(cx);
        view
    })
}

#[gpui::test]
fn commits_are_opened_and_compared_older_first(cx: &mut TestAppContext) {
    let backend = with_commits();
    let mut ui = commits(&backend, cx);
    assert!(ui.has("history-warning-0"));
    ui.click("history-row-1");
    assert_eq!(ui.last_event(), Some(HistoryEvent::Open("1".repeat(40))));
    // The same with keys, from the list that took the focus by itself.
    ui.keys("home shift-enter");
    assert!(ui.has("history-armed"));
    ui.keys("end enter");
    assert_eq!(
        ui.last_event(),
        Some(HistoryEvent::Compare {
            base: "2".repeat(40),
            target: "0".repeat(40)
        })
    );
    assert!(!ui.has("history-armed"));
    ui.keys("shift-enter escape");
    assert!(!ui.has("history-armed"));
    assert_eq!(ui.events().len(), 2);
    ui.click("history-working-tree");
    assert_eq!(ui.last_event(), Some(HistoryEvent::WorkingTree));
}

#[gpui::test]
fn the_card_of_a_commit_is_read_once_it_is_rested_on(cx: &mut TestAppContext) {
    let backend = with_commits();
    backend.answer(
        "get_commit_bodies",
        Value::Null,
        json!([{"commit_id": "0".repeat(40), "body": "Why it was done"}]),
    );
    let mut ui = commits(&backend, cx);
    ui.keys("home");
    assert!(backend.called("get_commit_bodies").is_empty());
    ui.cx.executor().advance_clock(Duration::from_millis(300));
    ui.settle();
    assert!(ui.has("history-card"));
    assert_eq!(
        backend.called("get_commit_bodies")[0]["commit_ids"],
        json!(["0".repeat(40)])
    );
}

#[gpui::test]
fn commits_that_cannot_be_read_are_not_called_none(cx: &mut TestAppContext) {
    let backend = with_commits();
    backend.fail("get_commit_graph", Value::Null, "no");
    let mut ui = commits(&backend, cx);
    assert!(ui.has("history-failed") && !ui.has("history-none"));
    backend.answer(
        "get_commit_graph",
        Value::Null,
        CommitGraphPayload::default(),
    );
    ui.update(|view, _, cx| view.set_filters(Some("x".into()), None, cx));
    ui.click("history-clear");
    assert_eq!(ui.last_event(), Some(HistoryEvent::ClearFilters));
}

fn svg() -> ImageSide {
    ImageSide {
        picture: Some(Picture {
            mime: "image/svg+xml".into(),
            bytes: b"<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"4\" height=\"4\"/>".to_vec(),
        }),
        error: None,
    }
}

#[gpui::test]
fn images_are_compared_in_three_ways(cx: &mut TestAppContext) {
    let mut ui: Ui<ImageDiff, ReadAgain> = open(no_keys, cx, |window, cx| {
        let mut view = ImageDiff::new(window, cx);
        view.start("a.svg", cx);
        view
    });
    ui.update(|view, _, cx| view.show([svg(), svg()], cx));
    assert!(ui.has("image-swipe"));
    ui.click("image-onion");
    assert!(ui.has("image-opacity") && !ui.has("image-swipe"));
    ui.click("image-2up");
    assert_eq!(ui.read(|view, _| view.comparison()), Comparison::TwoUp);
    ui.click("image-canvas-grid");
    // Nothing on either side is said, with the reason.
    let gone = || ImageSide {
        picture: None,
        error: Some("too large".into()),
    };
    ui.update(|view, _, cx| view.show([gone(), gone()], cx));
    assert!(!ui.has("image-swipe"));
}

fn review<'a>(
    backend: &Arc<MemoryBackend>,
    cx: &'a mut TestAppContext,
) -> Ui<'a, AiReviewPanel, ReviewEvent> {
    let backend = backend.clone();
    open(no_keys, cx, move |window, cx| {
        let (target, subject) =
            crate::model::ai_review::review_target(&crate::model::selection::Selection::File {
                path: "a.rs".into(),
                staged: false,
            })
            .expect("the working tree can be reviewed");
        AiReviewPanel::new(backend, "/r".into(), target, subject, window, cx)
    })
}

#[gpui::test]
fn findings_lead_to_their_lines(cx: &mut TestAppContext) {
    let backend = backend();
    let finding = AiReviewFinding {
        id: "f".into(),
        file_path: "a.rs".into(),
        start_line: Some(2),
        title: "Off by one".into(),
        anchor: AiReviewAnchor::Line,
        ..AiReviewFinding::default()
    };
    let ready = AiReadiness {
        ready: true,
        model: "local".into(),
        ..AiReadiness::default()
    };
    backend.answer("ai_status", Value::Null, ready).answer(
        "ai_review",
        Value::Null,
        AiReview {
            findings: vec![finding.clone()],
            ..AiReview::default()
        },
    );
    let mut ui = review(&backend, cx);
    // A model on this machine needs no yes.
    assert!(!ui.has("dialog"));
    assert_eq!(
        backend.called("ai_review")[0]["confirmed_model"],
        Value::Null
    );
    ui.click("review-place-0");
    assert_eq!(ui.last_event(), Some(ReviewEvent::Jump(finding)));
    backend.answer(
        "ai_review",
        Value::Null,
        AiReview {
            unparsed: true,
            generation: AiGeneration::default(),
            ..AiReview::default()
        },
    );
    ui.click("review-start");
    assert!(ui.has("review-unparsed") && !ui.has("review-place-0"));
}

#[gpui::test]
fn a_review_without_a_model_says_why(cx: &mut TestAppContext) {
    let backend = backend();
    backend.answer("ai_status", Value::Null, AiReadiness::default());
    let mut ui = review(&backend, cx);
    assert!(ui.has("review-failed"));
    assert!(backend.called("ai_review").is_empty());
    backend.fail("ai_status", Value::Null, "the settings are damaged");
    ui.click("review-start");
    assert!(ui.has("review-failed"));
    assert!(backend.called("ai_review").is_empty());
}
