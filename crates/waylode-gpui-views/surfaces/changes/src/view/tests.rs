// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The viewer, driven through its real keys and clicks.

use std::sync::Arc;
use std::time::Duration;

use gpui::{Modifiers, MouseButton, TestAppContext};
use serde_json::{json, Value};
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::{Destination, MemoryPrefs, SurfaceEvent, ToastKind};

use super::*;
use crate::backend::OriginThread;
use crate::memory::{MemoryBackend, MemoryOutlet};
use crate::wire::{
    CodeintelBlastLayer, CodeintelBlastRadius, CodeintelFileSymbol, CodeintelFileSymbols,
    CodeintelLayeredImpact, CodeintelNeighbors, CodeintelSymbolHit, CommitDetails,
    CommitFileChange, DiffPayload, DiscardFile, DiscardKind, DiscardPlan, Discarded, FileBlob,
    Guarded, LeftFile, LfsObjectPreview, RepoTaskProgressEvent, StashEntry, StashList,
};

type View<'a> = Ui<'a, ChangesView, SurfaceEvent>;

const REPO: &str = "/work/one";

const ONE: &str = "diff --git a/src/one.rs b/src/one.rs\nindex 1111111..2222222 100644\n--- a/src/one.rs\n+++ b/src/one.rs\n@@ -30,4 +30,5 @@ fn start()\n let a = 1;\n-let b = old_call();\n+let b = new_call();\n+let c = 3;\n end\n@@ -80,2 +81,2 @@ fn stop()\n-gone\n+come\n end\n";

fn diff(text: &str) -> DiffPayload {
    DiffPayload {
        text: text.into(),
        ..DiffPayload::default()
    }
}

fn status(path: &str, staged: bool) -> FileStatus {
    FileStatus {
        path: path.into(),
        status_code: "M".into(),
        is_staged: staged,
        additions: 3,
        deletions: 2,
        ..FileStatus::default()
    }
}

fn change(path: &str) -> CommitFileChange {
    CommitFileChange {
        path: path.into(),
        status_code: "M".into(),
        additions: 1,
        deletions: 1,
    }
}

fn file(path: &str) -> Selection {
    Selection::File {
        path: path.into(),
        staged: false,
    }
}

fn commit(oid: &str, path: Option<&str>) -> Selection {
    Selection::Commit {
        oid: oid.into(),
        path: path.map(str::to_string),
        parent: None,
    }
}

/// A working tree with two changed files.
fn two_files() -> Arc<MemoryBackend> {
    let backend = Arc::new(MemoryBackend::new());
    backend
        .answer(
            "get_status",
            Value::Null,
            [status("src/one.rs", false), status("src/two.rs", false)],
        )
        .answer("get_file_diff", Value::Null, diff(ONE))
        .answer(
            "get_file_diff",
            json!({"file_path": "src/two.rs"}),
            diff(&ONE.replace("one.rs", "two.rs")),
        )
        .answer("syntax_highlight", Value::Null, json!([]))
        .answer("cancel_read", Value::Null, true)
        .answer("codeintel_cancel", Value::Null, true);
    backend
}

fn show<'a>(
    backend: &Arc<MemoryBackend>,
    selection: Selection,
    cx: &'a mut TestAppContext,
) -> View<'a> {
    let backend = backend.clone();
    open(bind_keys, cx, move |window, cx| {
        let prefs = MemoryPrefs::shared();
        ChangesView::new(
            backend,
            prefs,
            REPO,
            selection,
            Defaults::default(),
            window,
            cx,
        )
    })
}

fn toasts(ui: &View) -> Vec<(ToastKind, String)> {
    ui.events()
        .into_iter()
        .filter_map(|event| match event {
            SurfaceEvent::Toast(toast) => Some((toast.kind, toast.message)),
            _ => None,
        })
        .collect()
}

fn last_toast(ui: &View) -> String {
    toasts(ui).pop().map(|(_, text)| text).unwrap_or_default()
}

fn title(ui: &mut View) -> String {
    ui.read(|view, _| view.title())
}

fn selected(ui: &mut View) -> Vec<usize> {
    ui.read(|view, _| view.selected.iter().copied().collect())
}

/// The picked lines of a call's patch, as `+new` and `-old`.
fn patch_lines(call: &Value) -> Vec<String> {
    let hunks = call["file_patch"]["hunks"].as_array().expect("hunks");
    let lines = hunks.iter().flat_map(|hunk| {
        let lines = hunk["lines"].as_array().expect("lines");
        lines.iter().filter_map(|line| {
            if line["is_selected"] != true {
                return None;
            }
            let text = line["content"].as_str().unwrap_or_default();
            match line["line_type"].as_str() {
                Some("Addition") => Some(format!("+{text}")),
                Some("Deletion") => Some(format!("-{text}")),
                _ => None,
            }
        })
    });
    lines.collect()
}

#[gpui::test]
fn a_hunk_is_staged_once_with_the_index_it_was_read_from(cx: &mut TestAppContext) {
    let backend = two_files();
    backend.answer("stage_selective_patch", Value::Null, ());
    let mut ui = show(&backend, file("src/one.rs"), cx);
    assert!(ui.has("rail-row-0") && ui.has("diff-row-4"));
    // Two presses before the first answer.
    ui.update(|view, _, cx| {
        view.stage_hunk(4, cx);
        view.stage_hunk(4, cx);
    });
    let calls = backend.called("stage_selective_patch");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["index_id"], "1111111");
    assert_eq!(
        patch_lines(&calls[0]),
        [
            "-let b = old_call();",
            "+let b = new_call();",
            "+let c = 3;"
        ]
    );
    // The button does the same, and both reads are made again.
    backend.forget_calls();
    ui.click("hunk-stage-10");
    let calls = backend.called("stage_selective_patch");
    assert_eq!(patch_lines(&calls[0]), ["-gone", "+come"]);
    assert_eq!(backend.called("get_file_diff").len(), 1);
    assert_eq!(backend.called("get_status").len(), 1);
    assert!(ui
        .events()
        .contains(&SurfaceEvent::RepositoryChanged(REPO.into())));
}

#[gpui::test]
fn lines_are_picked_with_boxes_drags_and_keys(cx: &mut TestAppContext) {
    let backend = two_files();
    backend
        .answer("stage_selective_patch", Value::Null, ())
        .fail("stage_selective_patch", Value::Null, "the index moved");
    let mut ui = show(&backend, file("src/one.rs"), cx);
    ui.click("diff-pick-7");
    assert_eq!(selected(&mut ui), [7]);
    assert!(ui.has("lines-bar"));
    ui.click("diff-pick-8");
    ui.click("lines-stage");
    let calls = backend.called("stage_selective_patch");
    assert_eq!(
        patch_lines(&calls[0]),
        ["+let b = new_call();", "+let c = 3;"]
    );
    // A failure is said, and the lines stay picked.
    assert_eq!(
        last_toast(&ui),
        "Couldn't stage these changes: the index moved"
    );
    assert_eq!(selected(&mut ui), [7, 8]);
    ui.click("lines-clear");
    assert!(!ui.has("lines-bar"));

    // A drag over the numbers takes the changes between.
    let at = |ui: &mut View, line: usize| {
        let name: &'static str = Box::leak(format!("diff-line-{line}-gutter").into_boxed_str());
        let bounds = ui.cx.debug_bounds(name).expect("a gutter");
        gpui::point(bounds.right() - gpui::px(20.), bounds.center().y)
    };
    let (from, to) = (at(&mut ui, 6), at(&mut ui, 8));
    let none = Modifiers::default();
    ui.cx.simulate_mouse_down(from, MouseButton::Left, none);
    ui.cx.simulate_mouse_move(to, MouseButton::Left, none);
    ui.cx.simulate_mouse_up(to, MouseButton::Left, none);
    ui.settle();
    assert_eq!(selected(&mut ui), [6, 7, 8]);

    // The keys: escape clears, space toggles, shift extends.
    ui.keys("escape");
    assert!(selected(&mut ui).is_empty());
    ui.update(|view, window, cx| {
        window.focus(&view.rows_focus, cx);
        view.go_to_line(5, cx);
    });
    ui.keys("down space");
    assert_eq!(selected(&mut ui), [6]);
    ui.keys("shift-down shift-down");
    assert_eq!(selected(&mut ui), [6, 7, 8]);
    ui.keys("u");
    assert!(backend.called("unstage_selective_patch").is_empty());
    ui.keys("s");
    assert_eq!(backend.called("stage_selective_patch").len(), 2);
    ui.keys("secondary-c");
    let copied = ui.cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(
        copied.as_deref(),
        Some("let b = old_call();\nlet b = new_call();\nlet c = 3;")
    );
}

#[gpui::test]
fn a_partial_or_blank_free_diff_cannot_be_staged(cx: &mut TestAppContext) {
    let backend = two_files();
    backend.answer(
        "get_file_diff",
        json!({"file_path": "src/one.rs"}),
        DiffPayload {
            text: ONE.into(),
            truncated: true,
            truncation_reason: Some("is larger than we read in one go".into()),
        },
    );
    let mut ui = show(&backend, file("src/one.rs"), cx);
    assert!(ui.has("diff-cut") && !ui.has("file-discard"));
    ui.click("hunk-stage-4");
    ui.keys("a s shift-s shift-d");
    assert!(backend.called("stage_selective_patch").is_empty());
    assert!(backend.called("stage_file").is_empty());
    assert!(backend.called("preview_discard").is_empty());
    ui.click("copy-patch");
    assert_eq!(
        last_toast(&ui),
        "Copied a partial patch — this diff is larger than we read in one go."
    );

    ui.update(|view, _, cx| view.set_selection(file("src/two.rs"), cx));
    assert!(!ui.has("diff-cut"));
    ui.click("toggle-blanks");
    let call = backend.called("get_file_diff").pop().expect("a read");
    assert_eq!(call["ignore_whitespace"], true);
    ui.click("diff-pick-7");
    ui.click("hunk-stage-4");
    assert!(selected(&mut ui).is_empty());
    assert!(backend.called("stage_selective_patch").is_empty());
}

#[gpui::test]
fn a_discarded_hunk_can_be_brought_back_where_it_was(cx: &mut TestAppContext) {
    let backend = two_files();
    let token: Guarded<String> = "token-1".to_string().into();
    backend
        .answer("discard_selective_patch", Value::Null, token)
        .answer("undo_selective_discard", Value::Null, Guarded::from(()));
    let mut ui = show(&backend, file("src/one.rs"), cx);
    ui.click("hunk-discard-4");
    let call = &backend.called("discard_selective_patch")[0];
    assert_eq!(call["worktree_id"], "2222222");
    assert!(ui.has("undo-bar"));
    // Another repository came on screen: the undo still goes to the first.
    ui.update(|view, _, cx| view.set_repository("/work/other", file("src/one.rs"), cx));
    ui.click("undo");
    let call = &backend.called("undo_selective_discard")[0];
    assert_eq!(
        (&call["repo_path"], &call["undo_token"]),
        (&json!(REPO), &json!("token-1"))
    );
    assert!(!ui.has("undo-bar"));

    ui.click("hunk-discard-10");
    assert!(ui.has("undo-bar"));
    ui.cx.executor().advance_clock(Duration::from_secs(31));
    ui.settle();
    assert!(!ui.has("undo-bar"));
}

#[gpui::test]
fn a_file_is_discarded_only_after_a_yes(cx: &mut TestAppContext) {
    let backend = two_files();
    let plan = DiscardPlan {
        checkout: REPO.into(),
        files: vec![DiscardFile {
            path: "src/one.rs".into(),
            kind: DiscardKind::Modified,
            token: "seen".into(),
        }],
        left: vec![],
    };
    let done = Discarded {
        discarded: 1,
        stash_message: "waylode: discarded".into(),
        stash_oid: Some("abc".into()),
        remaining: Some(vec![]),
        ..Discarded::default()
    };
    let entry = |index: usize, oid: &str| StashEntry {
        index,
        oid: oid.into(),
        ..StashEntry::default()
    };
    backend
        .answer("preview_discard", Value::Null, plan)
        .answer("discard_changes_batch", Value::Null, Guarded::from(done))
        .answer(
            "stash_list",
            Value::Null,
            StashList {
                entries: vec![entry(0, "newer"), entry(1, "abc")],
                truncated: false,
            },
        )
        .answer(
            "stash_action",
            Value::Null,
            Guarded::from(String::from("ok")),
        );
    let mut ui = show(&backend, file("src/one.rs"), cx);
    ui.click("file-discard");
    assert!(ui.has("dialog"));
    ui.click("dialog-cancel");
    assert!(backend.called("discard_changes_batch").is_empty());
    ui.keys("shift-d");
    ui.click("dialog-confirm");
    let call = &backend.called("discard_changes_batch")[0];
    assert_eq!(
        call["files"],
        json!([{"path": "src/one.rs", "token": "seen"}])
    );
    // The entry is found by its id, wherever it stands now.
    ui.click("undo");
    let call = &backend.called("stash_action")[0];
    assert_eq!(
        (&call["action"], &call["index"], &call["expected_oid"]),
        (&json!("pop"), &json!(1), &json!("abc"))
    );

    // What cannot be saved first is asked in other words.
    backend
        .answer(
            "preview_discard",
            Value::Null,
            DiscardPlan {
                checkout: REPO.into(),
                files: vec![],
                left: vec![LeftFile {
                    path: "src/one.rs".into(),
                    reason: "it is a submodule".into(),
                }],
            },
        )
        .fail("discard_changes", Value::Null, "locked");
    ui.click("file-discard");
    ui.click("dialog-confirm");
    assert_eq!(
        backend.called("discard_changes")[0]["file_path"],
        "src/one.rs"
    );
    assert_eq!(last_toast(&ui), "Couldn't discard the changes: locked");
}

#[gpui::test]
fn a_whole_file_is_staged_and_a_rename_unstaged_as_two_paths(cx: &mut TestAppContext) {
    let backend = two_files();
    backend
        .answer("stage_file", Value::Null, Guarded::from(()))
        .answer("change_index", Value::Null, Guarded::from(2usize))
        .fail("unstage_file", Value::Null, "no");
    let mut ui = show(&backend, file("src/one.rs"), cx);
    ui.click("file-stage");
    assert_eq!(backend.called("stage_file")[0]["file_path"], "src/one.rs");

    let renamed = FileStatus {
        old_path: Some("src/was.rs".into()),
        status_code: "R".into(),
        ..status("src/one.rs", true)
    };
    backend.answer("get_status", Value::Null, [renamed]);
    ui.update(|view, _, cx| {
        let selection = Selection::File {
            path: "src/one.rs".into(),
            staged: true,
        };
        view.set_selection(selection, cx);
        view.refresh(cx);
    });
    assert!(!ui.has("file-discard"));
    ui.click("file-stage");
    let call = &backend.called("change_index")[0];
    assert_eq!(call["file_paths"], json!(["src/one.rs", "src/was.rs"]));
    assert_eq!(call["action"], "unstage");
    assert!(backend.called("unstage_file").is_empty());
}

#[gpui::test]
fn a_failed_read_is_not_an_empty_diff(cx: &mut TestAppContext) {
    let backend = two_files();
    backend
        .fail("get_file_diff", Value::Null, "the object is missing")
        .fail("get_status", Value::Null, "index is locked");
    let mut ui = show(&backend, file("src/one.rs"), cx);
    assert!(ui.has("diff-failed") && !ui.has("diff-empty"));
    assert!(ui.has("files-failed") && !ui.has("rail-empty"));
    backend
        .answer("get_file_diff", Value::Null, diff(ONE))
        .answer("get_status", Value::Null, [status("src/one.rs", false)]);
    ui.click("diff-retry");
    ui.click("files-retry");
    assert!(ui.has("diff-row-4") && ui.has("rail-row-0"));
    assert!(!ui.has("diff-failed") && !ui.has("files-failed"));
    // A later read that fails keeps the rows and says that they are old.
    backend.fail("get_file_diff", Value::Null, "gone");
    ui.update(|view, _, cx| view.refresh(cx));
    assert!(ui.has("diff-failed") && ui.has("diff-row-4"));
}

#[gpui::test]
fn only_the_last_selection_is_shown(cx: &mut TestAppContext) {
    let backend = two_files();
    let mut ui = show(&backend, file("src/one.rs"), cx);
    backend.forget_calls();
    ui.update(|view, _, cx| {
        view.set_selection(file("src/two.rs"), cx);
        view.set_selection(file("src/one.rs"), cx);
        view.set_selection(file("src/two.rs"), cx);
    });
    assert_eq!(title(&mut ui), "src/two.rs");
    // Reads that were passed over are stopped by their id.
    let asked = backend.called("cancel_read");
    assert_eq!(asked.len(), 2);

    // The last commit picked wins, even when another is asked for at once.
    for oid in ["aaaaaaaa", "bbbbbbbb"] {
        backend
            .answer(
                "get_commit_files",
                json!({"commit_id": oid}),
                [change(&format!("{oid}.rs"))],
            )
            .answer(
                "get_commit_details",
                json!({"commit_id": oid}),
                CommitDetails {
                    id: oid.into(),
                    summary: format!("Change {oid}"),
                    changed_files: vec![change(&format!("{oid}.rs"))],
                    ..CommitDetails::default()
                },
            );
    }
    backend.answer("get_commit_file_diff", Value::Null, diff(ONE));
    ui.update(|view, _, cx| {
        view.pick_commit("aaaaaaaa".into(), cx);
        view.pick_commit("bbbbbbbb".into(), cx);
    });
    let shown = ui.read(|view, _| view.selection().clone());
    assert_eq!(shown, commit("bbbbbbbb", Some("bbbbbbbb.rs")));
    assert_eq!(ui.read(|view, _| view.change_label()), "Change bbbbbbbb");
    // A list that cannot be read moves nothing and is said.
    ui.update(|view, _, cx| view.pick_commit("cccc".into(), cx));
    assert_eq!(ui.read(|view, _| view.selection().clone()), shown);
    assert!(last_toast(&ui).starts_with("Couldn't list the files of this commit"));
}

#[gpui::test]
fn the_rail_lists_filters_folds_and_opens_files(cx: &mut TestAppContext) {
    let backend = two_files();
    let mut ui = show(&backend, file("src/one.rs"), cx);
    ui.click("rail-row-1");
    assert_eq!(title(&mut ui), "src/two.rs");
    ui.keys("up enter");
    assert_eq!(title(&mut ui), "src/one.rs");
    ui.keys("alt-down");
    assert_eq!(title(&mut ui), "src/two.rs");
    ui.click("file-next");
    assert_eq!(title(&mut ui), "src/two.rs");
    ui.click("file-previous");
    assert_eq!(title(&mut ui), "src/one.rs");

    ui.click("rail-tree");
    assert!(ui.has("rail-row-2"));
    ui.click("rail-row-0");
    assert!(!ui.has("rail-row-1"));
    ui.keys("right");
    assert!(ui.has("rail-row-2"));
    ui.click("rail-list");

    ui.click("rail-filter");
    ui.type_text("two");
    assert!(ui.has("rail-row-0") && !ui.has("rail-row-1"));
    ui.keys("escape");
    assert!(ui.has("rail-row-1"));

    // A viewed file can be folded away, and the unviewed one is next.
    ui.click("toggle-viewed");
    ui.click("rail-collapse-viewed");
    assert!(!ui.has("rail-row-1"));
    ui.update(|view, window, cx| window.focus(&view.rows_focus, cx));
    ui.keys("] f");
    assert_eq!(title(&mut ui), "src/two.rs");
    ui.click("toggle-viewed");
    ui.update(|view, window, cx| window.focus(&view.rows_focus, cx));
    ui.keys("] f");
    assert_eq!(last_toast(&ui), "All files in this diff are marked viewed.");

    let width = |ui: &mut View| ui.read(|view, _| view.rail_width);
    ui.click("rail-resize");
    ui.update(|view, _, cx| view.set_rail_width(9_000., cx));
    assert_eq!(width(&mut ui), 520.);
    ui.click("rail-hide");
    assert!(!ui.has("rail"));
    ui.click("toolbar-files");
    assert!(ui.has("rail"));
}

#[gpui::test]
fn a_cut_list_of_files_says_so(cx: &mut TestAppContext) {
    let backend = two_files();
    backend
        .answer(
            "get_commit_details",
            Value::Null,
            CommitDetails {
                id: "aaaaaaaa".into(),
                changed_files: vec![change("a.rs")],
                files_total_count: Some(900),
                files_list_truncated: true,
                ..CommitDetails::default()
            },
        )
        .answer("get_commit_diff", Value::Null, diff(ONE));
    let mut ui = show(&backend, commit("aaaaaaaa", None), cx);
    let note = ui.read(|view, _| view.rail.truncation_note());
    assert!(note.contains("900"), "{note}");
    // A commit is not staged.
    assert!(!ui.has("hunk-stage-4") && !ui.has("diff-pick-7") && !ui.has("file-stage"));
    ui.click("rail-row-0");
    let call = &backend.called("get_commit_file_diff")[0];
    assert_eq!(call["file_path"], "a.rs");
}

#[gpui::test]
fn find_steps_through_matches_and_says_a_bad_pattern(cx: &mut TestAppContext) {
    let backend = two_files();
    let mut ui = show(&backend, file("src/one.rs"), cx);
    ui.keys("secondary-f");
    ui.type_text("end");
    let label = |ui: &mut View| ui.read(|view, _| view.search.result.label(view.search.current));
    assert_eq!(label(&mut ui), "1 of 2");
    ui.keys("enter");
    assert_eq!(label(&mut ui), "2 of 2");
    assert_eq!(ui.read(|view, _| view.current_line()), 13);
    ui.keys("shift-enter");
    assert_eq!(label(&mut ui), "1 of 2");
    ui.keys("f3");
    assert_eq!(label(&mut ui), "2 of 2");
    ui.click("find-regex");
    ui.click("diff-find");
    ui.type_text("(");
    assert_eq!(label(&mut ui), "bad pattern");
    ui.keys("escape");
    assert!(!ui.has("diff-find-bar"));
    assert!(ui.read(|view, _| view.search.result.matches.is_empty()));
}

#[gpui::test]
fn the_layout_changes_and_keys_step_through_changes(cx: &mut TestAppContext) {
    let backend = two_files();
    let long: String = (0..400).map(|n| format!("+line {n}\n")).collect();
    let long = format!("{ONE}@@ -200,1 +201,401 @@\n{long} last\n@@ -900 +1301 @@\n-x\n+y\n");
    backend.answer(
        "get_file_diff",
        json!({"file_path": "src/one.rs"}),
        diff(&long),
    );
    let mut ui = show(&backend, file("src/one.rs"), cx);
    let here = |ui: &mut View| ui.read(|view, _| view.current_line());
    ui.keys("alt-pagedown");
    assert_eq!(here(&mut ui), 6);
    ui.keys("alt-pagedown alt-pagedown alt-pagedown");
    let last = here(&mut ui);
    assert!(last > 400, "{last}");
    assert!(ui.has(&format!("diff-row-{last}")) && !ui.has("diff-row-4"));
    ui.click("layout-split");
    assert_eq!(here(&mut ui), last);
    assert!(!ui.has("diff-row-4"));
    ui.click("toggle-wrap");
    assert!(ui.has("diff-map"));
    ui.keys("alt-pageup");
    assert!(here(&mut ui) < last);
    ui.click("layout-unified");
    ui.update(|view, window, cx| window.focus(&view.rows_focus, cx));
    ui.keys("home");
    assert!(ui.has("diff-row-4"));
    // The map leads to the place that is pressed.
    ui.click("diff-map");
    let middle = here(&mut ui);
    assert!((150..280).contains(&middle), "{middle}");
}

#[gpui::test]
fn more_of_the_file_is_read_once_and_a_failure_is_said(cx: &mut TestAppContext) {
    let backend = two_files();
    let text: String = (1..=120).map(|n| format!("l{n}\n")).collect();
    backend.answer("get_file_content", Value::Null, text);
    let mut ui = show(&backend, file("src/one.rs"), cx);
    let count =
        |ui: &mut View| ui.read(|view, _| view.document().map_or(0, |doc| doc.diff.lines.len()));
    let before = count(&mut ui);
    ui.click("hunk-above-4");
    assert_eq!(count(&mut ui), before + 20);
    ui.click("hunk-above-4");
    assert_eq!(count(&mut ui), before + 29);
    let calls = backend.called("get_file_content");
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["commit_id"], Value::Null);
    assert!(!ui.has("hunk-above-4"));

    // The same file read again with the same text keeps what was unfolded.
    ui.update(|view, _, cx| view.refresh(cx));
    assert_eq!(count(&mut ui), before + 29);

    backend.fail("get_file_content", Value::Null, "it is gone");
    ui.update(|view, _, cx| view.set_selection(file("src/two.rs"), cx));
    ui.click("hunk-above-4");
    assert_eq!(
        last_toast(&ui),
        "Couldn't load context for src/two.rs: it is gone"
    );
    assert_eq!(count(&mut ui), before);
}

#[gpui::test]
fn comments_are_written_kept_and_sent(cx: &mut TestAppContext) {
    let backend = two_files();
    let mut ui = show(&backend, file("src/one.rs"), cx);
    assert!(!ui.has("toggle-comments"));
    ui.click("diff-comment-line-7");
    ui.type_text("name it better");
    // The draft waits while another file is on screen.
    ui.update(|view, _, cx| view.set_selection(file("src/two.rs"), cx));
    assert!(!ui.has("comment-composer"));
    ui.update(|view, _, cx| view.set_selection(file("src/one.rs"), cx));
    ui.click("diff-comment-line-7");
    assert_eq!(
        ui.read(|view, cx| view.note.read(cx).text().to_string()),
        "name it better"
    );
    // Another line: what was written is not dropped unasked.
    ui.click("diff-comment-line-13");
    assert!(ui.has("dialog"));
    ui.click("dialog-cancel");
    ui.click("comment-add");
    let comment = ui.read(|view, _| view.comment_list()[0].clone());
    assert_eq!(
        (comment.file_path.as_str(), comment.start_line),
        ("src/one.rs", 31)
    );
    assert_eq!(comment.snippet, "+let b = new_call();");

    // No way to an agent, no button that sends.
    ui.click("toggle-comments");
    assert!(ui.has("comments-drawer") && !ui.has("comments-send"));
    let outlet = Arc::new(MemoryOutlet::with_thread(OriginThread {
        key: "t1".into(),
        title: "Fix it".into(),
    }));
    let given = outlet.clone();
    ui.update(|view, _, cx| view.set_outlet(given, cx));
    ui.click("comments-send");
    let sent = outlet.sent();
    assert_eq!(sent[0].0, format!("terminal {REPO}"));
    assert!(sent[0].1.contains("name it better") && sent[0].1.contains("src/one.rs"));
    assert_eq!(last_toast(&ui), "Sent 1 review comment to agent.");
    ui.click("comments-to-thread");
    ui.click("comments-to-manvi");
    let places: Vec<String> = outlet.sent().into_iter().map(|(place, _)| place).collect();
    assert_eq!(places[1..], ["box t1", "box new"]);

    let refuse = Arc::new(MemoryOutlet::refusing(
        "No agent is running in this checkout.",
    ));
    ui.update(|view, _, cx| view.set_outlet(refuse, cx));
    ui.click("comments-send");
    assert_eq!(last_toast(&ui), "No agent is running in this checkout.");

    ui.click("comments-clear");
    ui.click("dialog-confirm");
    assert!(!ui.has("comments-drawer") && !ui.has("toggle-comments"));
}

#[gpui::test]
fn picked_lines_get_one_comment(cx: &mut TestAppContext) {
    let backend = two_files();
    let mut ui = show(&backend, file("src/one.rs"), cx);
    ui.click("diff-pick-7");
    ui.click("diff-pick-8");
    ui.click("lines-comment");
    ui.type_text("both");
    ui.keys("secondary-enter");
    let comment = ui.read(|view, _| view.comment_list()[0].clone());
    assert_eq!((comment.start_line, comment.end_line), (31, 32));
    assert_eq!(comment.snippet, "+let b = new_call();\n+let c = 3;");
    ui.click("toggle-comments");
    ui.click("comment-remove-0");
    assert!(ui.read(|view, _| view.comment_list().is_empty()));
}

#[gpui::test]
fn a_symbol_leads_to_its_definition(cx: &mut TestAppContext) {
    let backend = two_files();
    let symbol = CodeintelFileSymbol {
        symbol_name: "start".into(),
        qualified_name: "start".into(),
        span_start_line: 20,
        span_end_line: 60,
        ..CodeintelFileSymbol::default()
    };
    let mut neighbours = CodeintelNeighbors {
        target: "start".into(),
        ..CodeintelNeighbors::default()
    };
    neighbours.callers.total = 4;
    neighbours.callees.total = 2;
    backend
        .answer("get_head_id", Value::Null, "abc")
        .answer(
            "codeintel_symbols_for_file",
            Value::Null,
            CodeintelFileSymbols {
                available: true,
                head_matches: true,
                items: vec![symbol],
                ..CodeintelFileSymbols::default()
            },
        )
        .answer("codeintel_neighbors", Value::Null, [neighbours])
        .answer(
            "codeintel_search",
            json!({"query": "start"}),
            CodeintelResponse {
                available: true,
                items: vec![CodeintelSymbolHit {
                    symbol_name: "start".into(),
                    file_path: "src/lib.rs".into(),
                    kind: "function".into(),
                    span_start_line: 12,
                    span_end_line: 40,
                    score: 1.,
                }],
                total: 1,
                shown: 1,
                ..CodeintelResponse::default()
            },
        )
        .answer(
            "codeintel_search",
            json!({"query": "new_call"}),
            CodeintelResponse::<CodeintelSymbolHit> {
                available: true,
                ..CodeintelResponse::default()
            },
        );
    let mut ui = show(&backend, file("src/one.rs"), cx);
    assert!(ui.has("symbol-counts"));
    ui.keys("g d");
    let to_file = |event: &SurfaceEvent| match event {
        SurfaceEvent::Go(Destination::File { path, line, .. }) => Some((path.clone(), *line)),
        _ => None,
    };
    assert_eq!(
        ui.last_event().as_ref().and_then(to_file),
        Some(("src/lib.rs".into(), Some(12)))
    );
    ui.click("symbol-suspects");
    assert!(matches!(
        ui.last_event(),
        Some(SurfaceEvent::Go(Destination::View {
            section: Some("suspects"),
            ..
        }))
    ));
    ui.update(|view, _, cx| view.go_to_definition("new_call".into(), cx));
    assert_eq!(
        last_toast(&ui),
        "No DevMap definition found for \"new_call\"."
    );
}

#[gpui::test]
fn the_reach_of_a_change_is_shown_or_said_to_be_unknown(cx: &mut TestAppContext) {
    let backend = two_files();
    backend.fail("codeintel_impact_at_rung", Value::Null, "no index");
    let mut ui = show(&backend, file("src/one.rs"), cx);
    assert!(ui.has("impact-unavailable") && ui.has("blast") && !ui.has("blast-head"));

    let layer = CodeintelBlastLayer {
        depth: 1,
        nodes: vec!["src/a.rs::go".into()],
        node_count: 1,
        ..CodeintelBlastLayer::default()
    };
    let reach = CodeintelLayeredImpact {
        available: true,
        blast_radius: CodeintelBlastRadius {
            total_impacted: 1,
            layers: CodeintelResponse {
                available: true,
                items: vec![layer],
                ..CodeintelResponse::default()
            },
            ..CodeintelBlastRadius::default()
        },
        ..CodeintelLayeredImpact::default()
    };
    backend
        .answer("codeintel_impact_layered_many", Value::Null, [reach])
        .answer(
            "codeintel_impact_at_rung",
            Value::Null,
            CodeintelResponse::<CodeintelEdge> {
                available: true,
                total: 7,
                ..CodeintelResponse::default()
            },
        )
        .answer("get_status", Value::Null, [status("src/one.rs", false)]);
    ui.update(|view, _, cx| view.refresh(cx));
    assert!(ui.has("impact-edges"));
    ui.click("blast-head");
    assert!(ui.has("blast-body"));
    let seeds = backend.called("codeintel_impact_layered_many").pop();
    assert_eq!(seeds.expect("a walk")["targets"], json!(["src/one.rs"]));
    ui.click("impact-rung");
    ui.click("menu-row-3");
    let call = backend.called("codeintel_impact_at_rung").pop();
    assert_eq!(call.expect("a read")["min_rung"], "deterministic");
}

#[gpui::test]
fn a_text_image_can_be_seen_as_artwork_or_text(cx: &mut TestAppContext) {
    let backend = two_files();
    let svg = "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"8\" height=\"8\"></svg>";
    backend
        .answer(
            "get_file_diff",
            json!({"file_path": "art.svg"}),
            diff(&ONE.replace("src/one.rs", "art.svg")),
        )
        .answer(
            "get_file_blob",
            Value::Null,
            FileBlob {
                path: "art.svg".into(),
                mime: "image/svg+xml".into(),
                text: Some(svg.into()),
                ..FileBlob::default()
            },
        );
    let mut ui = show(&backend, file("art.svg"), cx);
    assert!(ui.has("image-diff") && !ui.has("diff-row-4"));
    let read: Vec<Value> = backend
        .called("get_file_blob")
        .iter()
        .map(|call| call["commit_id"].clone())
        .collect();
    assert_eq!(read, [json!("HEAD"), Value::Null]);
    ui.click("svg-code");
    assert!(ui.has("diff-row-4") && !ui.has("image-diff"));
    ui.click("svg-visual");
    assert!(ui.has("image-diff"));
    // Finding needs the text.
    ui.keys("secondary-f");
    assert!(ui.has("diff-find-bar") && ui.has("diff-row-4"));
}

#[gpui::test]
fn files_kept_by_lfs_are_pulled_on_demand(cx: &mut TestAppContext) {
    let (old, new) = ("a".repeat(64), "b".repeat(64));
    let text = format!("diff --git a/big.bin b/big.bin\nindex 1111111..2222222 100644\n--- a/big.bin\n+++ b/big.bin\n@@ -1,3 +1,3 @@\n version https://git-lfs.github.com/spec/v1\n-oid sha256:{old}\n-size 10\n+oid sha256:{new}\n+size 2000\n");
    let backend = two_files();
    let preview = LfsObjectPreview {
        oid: new.clone(),
        ..LfsObjectPreview::default()
    };
    backend
        .answer(
            "get_file_diff",
            json!({"file_path": "big.bin"}),
            diff(&text),
        )
        .answer("lfs_read_object_preview", Value::Null, preview)
        .progress(RepoTaskProgressEvent::default())
        .fail("lfs_pull", Value::Null, "no network");
    let mut ui = show(&backend, file("big.bin"), cx);
    assert!(ui.has("lfs-card") && !ui.has("diff-row-4"));
    assert_eq!(backend.called("lfs_read_object_preview").len(), 2);
    ui.click("lfs-pull");
    assert_eq!(last_toast(&ui), "Git LFS pull failed: no network");
    assert!(ui.has("lfs-error"));
    backend.answer(
        "lfs_pull",
        Value::Null,
        Guarded::from(String::from("pulled")),
    );
    ui.click("lfs-pull");
    assert_eq!(
        toasts(&ui).pop(),
        Some((ToastKind::Success, "Git LFS objects pulled".into()))
    );
    assert_eq!(backend.called("lfs_read_object_preview").len(), 4);
    ui.click("lfs-raw");
    assert!(ui.has("diff-row-4") && ui.has("lfs-raw-note"));
    ui.click("lfs-back");
    assert!(ui.has("lfs-card"));
}

#[gpui::test]
fn a_merge_is_compared_with_the_parent_that_is_picked(cx: &mut TestAppContext) {
    let backend = two_files();
    backend
        .answer(
            "get_commit_details",
            Value::Null,
            CommitDetails {
                id: "aaaaaaaa".into(),
                parent_ids: vec!["p1".into(), "p2".into()],
                changed_files: vec![change("a.rs")],
                ..CommitDetails::default()
            },
        )
        .answer("get_commit_diff", Value::Null, diff(""));
    let mut ui = show(&backend, commit("aaaaaaaa", None), cx);
    assert!(ui.has("diff-empty"));
    backend.answer("get_commit_diff", json!({"parent_index": 2}), diff(ONE));
    ui.click("parent-2");
    assert!(ui.has("diff-row-4"));
    let call = backend.called("get_commit_details").pop();
    assert_eq!(call.expect("a read")["parent_index"], 2);
}

#[gpui::test]
fn the_history_tab_opens_reads_once_and_leads_back(cx: &mut TestAppContext) {
    let backend = two_files();
    let mut ui = show(&backend, file("src/one.rs"), cx);
    assert!(backend.called("get_commit_graph").is_empty());
    ui.keys("alt-h");
    assert!(ui.has("history"));
    assert_eq!(backend.called("get_commit_graph").len(), 1);
    assert!(ui.has("history-retry"));
    ui.keys("alt-h");
    assert!(ui.has("rail-row-0"));
    // The keys still work after the panel that had the focus is gone.
    ui.keys("alt-t");
    assert!(ui.has("turns"));
    ui.keys("alt-t alt-down");
    assert_eq!(title(&mut ui), "src/two.rs");
    ui.keys("alt-up");
    ui.click("toolbar-turns");
    assert!(ui.has("turns"));

    backend.answer("get_compare_diff", Value::Null, diff(ONE));
    backend.answer(
        "get_compare_files",
        Value::Null,
        json!({"files": [change("a.rs")], "truncated": false}),
    );
    ui.update(|view, window, cx| {
        let history = view.history.clone();
        let event = HistoryEvent::Compare {
            base: "aaaaaaaa".into(),
            target: "bbbbbbbb".into(),
        };
        view.on_history(&history, &event, window, cx);
    });
    assert!(ui.has("rail-exit-compare") && ui.has("rail-row-0"));
    backend.answer("get_commit_files", Value::Null, json!([]));
    ui.click("rail-exit-compare");
    let shown = ui.read(|view, _| view.selection().clone());
    assert_eq!(shown, commit("bbbbbbbb", None));
    ui.update(|view, window, cx| {
        let history = view.history.clone();
        view.on_history(&history, &HistoryEvent::WorkingTree, window, cx);
    });
    let shown = ui.read(|view, _| view.selection().clone());
    assert_eq!(shown, file("src/one.rs"));
}

#[gpui::test]
fn a_cloud_model_is_asked_only_after_a_yes(cx: &mut TestAppContext) {
    let backend = two_files();
    let ready = AiReadiness {
        ready: true,
        cloud: true,
        model: "big-model".into(),
        ..AiReadiness::default()
    };
    backend.answer("ai_status", Value::Null, ready).fail(
        "ai_review",
        Value::Null,
        "the model is busy",
    );
    let mut ui = show(&backend, file("src/one.rs"), cx);
    ui.click("review-with-ai");
    assert!(ui.has("dialog"));
    ui.click("dialog-cancel");
    assert!(backend.called("ai_review").is_empty());
    ui.click("review-with-ai");
    ui.click("dialog-confirm");
    let call = &backend.called("ai_review")[0];
    assert_eq!(call["confirmed_model"], "big-model");
    assert!(ui.has("review-failed"));
    ui.click("review-close");
    assert!(!ui.has("ai-review"));
}

#[gpui::test]
fn the_editor_opens_at_the_line(cx: &mut TestAppContext) {
    let backend = two_files();
    backend.fail("open_in_editor", Value::Null, "no editor is set");
    let mut ui = show(&backend, file("src/one.rs"), cx);
    ui.click("diff-pick-8");
    ui.keys("o");
    let call = &backend.called("open_in_editor")[0];
    assert_eq!(
        (&call["relative"], &call["line"]),
        (&json!("src/one.rs"), &json!(32))
    );
    assert!(last_toast(&ui).ends_with("no editor is set"));
}

#[gpui::test]
fn colours_that_fail_leave_the_code_readable(cx: &mut TestAppContext) {
    let backend = two_files();
    backend.fail("syntax_highlight", Value::Null, "unknown language");
    let mut ui = show(&backend, file("src/one.rs"), cx);
    assert!(ui.has("diff-line-7"));
    assert!(ui.read(|view, _| view.colour_error.is_some()));
    backend.forget_calls();
    ui.click("toggle-syntax");
    assert!(backend.called("syntax_highlight").is_empty());
    assert!(ui.read(|view, _| view.colour_error.is_none()));
}

#[gpui::test]
fn a_huge_diff_is_cut_and_says_so(cx: &mut TestAppContext) {
    let backend = two_files();
    let lines = "+x\n".repeat(300_100);
    let head = "diff --git a/src/one.rs b/src/one.rs\nindex 1111111..2222222 100644\n--- a/src/one.rs\n+++ b/src/one.rs\n@@ -0,0 +1,300100 @@\n";
    backend.answer(
        "get_file_diff",
        json!({"file_path": "src/one.rs"}),
        diff(&format!("{head}{lines}")),
    );
    let mut ui = show(&backend, file("src/one.rs"), cx);
    assert!(ui.has("diff-cut") && ui.has("diff-row-5") && !ui.has("diff-row-500"));
    assert_eq!(
        ui.read(|view, _| view.document().map(|doc| doc.diff.lines.len())),
        Some(300_000)
    );
    // Too long to color, and only a part: neither can be pressed.
    assert!(backend.called("syntax_highlight").is_empty());
    ui.click("toggle-syntax");
    ui.click("hunk-stage-4");
    assert!(backend.called("syntax_highlight").is_empty());
    assert!(backend.called("stage_selective_patch").is_empty());
    ui.click("layout-split");
    ui.update(|view, window, cx| window.focus(&view.rows_focus, cx));
    ui.keys("end");
    assert_eq!(ui.read(|view, _| view.current_line()), 299_999);
}
