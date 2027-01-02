// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::Arc;

use gpui::TestAppContext;
use serde_json::json;
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::SurfaceEvent;

use super::blocks::bind_keys;
use super::model::tests::document;
use super::proposal::tests::{file as proposed, snapshot as proposal};
use super::{ConflictsView, ProposalView};
use crate::backend::{Host, Scripted};
use crate::wire::*;

fn conflicted(path: &str) -> FileStatus {
    FileStatus {
        path: path.into(),
        is_conflicted: true,
        ..Default::default()
    }
}

fn snapshot(path: &str, revision: &str) -> ConflictSnapshot {
    ConflictSnapshot {
        file_path: path.into(),
        revision: revision.into(),
        document: Some(document(path, &[("ours", "theirs"), ("a", "b")])),
        worktree_mode: "100644".into(),
        ..Default::default()
    }
}

fn backend() -> Arc<Scripted> {
    let backend = Scripted::new();
    backend
        .on("status", vec![conflicted("src/a.rs"), conflicted("b.rs")])
        .on("repo_operation", None::<RepoOperation>)
        .on("mergetool_config", MergetoolConfig::default())
        .on("list_conflict_proposals", ProposalListReport::default())
        .on("conflict_snapshot", snapshot("src/a.rs", "r1"))
        .on("preview_conflict", "result\n");
    backend
}

fn show<'a>(host: &Host, cx: &'a mut TestAppContext) -> Ui<'a, ConflictsView, SurfaceEvent> {
    let host = host.clone();
    open(bind_keys, cx, |window, cx| {
        ConflictsView::new(host, window, cx)
    })
}

fn settle(ui: &mut Ui<ConflictsView, SurfaceEvent>) {
    ui.cx
        .executor()
        .advance_clock(std::time::Duration::from_secs(1));
    ui.settle();
}

#[gpui::test]
fn a_file_is_saved_once_every_block_has_a_choice(cx: &mut TestAppContext) {
    let backend = backend();
    let host = Host::scripted(&backend, "/r");
    let mut ui = show(&host, cx);
    assert!(ui.has("conflict-file-src/a.rs") && ui.has("conflict-0"));
    ui.click("conflict-save");
    assert!(backend.calls("save_conflict").is_empty());

    ui.click("conflict-ours-0");
    ui.keys("alt-down");
    ui.click("conflict-theirs-1");
    let staged = ConflictSaveOutcome {
        written: true,
        staged: true,
        ..Default::default()
    };
    backend
        .on("save_conflict", Guarded::allowed(staged))
        .on("status", vec![conflicted("b.rs")])
        .on("conflict_snapshot", snapshot("b.rs", "r1"));
    ui.keys("secondary-s");
    let calls = backend.calls("save_conflict");
    assert_eq!(calls.len(), 1);
    let request = &calls[0]["request"];
    assert_eq!(request["revision"], "r1");
    assert_eq!(
        request["choice"],
        json!({ "Chunks": ["AcceptOurs", "AcceptTheirs"] })
    );
    assert!(host.drafts.get("/r", "src/a.rs").is_none());
    assert!(!ui.has("conflict-file-src/a.rs"));
    assert!(ui
        .events()
        .contains(&SurfaceEvent::RepositoryChanged("/r".into())));
}

#[gpui::test]
fn choices_can_be_taken_back(cx: &mut TestAppContext) {
    let host = Host::scripted(&backend(), "/r");
    let mut ui = show(&host, cx);
    ui.click("conflict-theirs-0");
    ui.keys("secondary-z");
    let choices = |host: &Host| {
        host.drafts
            .get("/r", "src/a.rs")
            .unwrap()
            .state
            .choices
            .clone()
    };
    assert_eq!(choices(&host)[0], ConflictResolutionChoice::Unresolved);
    ui.keys("secondary-shift-z");
    assert_eq!(choices(&host)[0], ConflictResolutionChoice::AcceptTheirs);
    ui.click("conflict-all");
    // Accept all current, which leaves the first as it is.
    ui.click("menu-row-2");
    use ConflictResolutionChoice::{AcceptOurs, AcceptTheirs};
    assert_eq!(choices(&host), [AcceptTheirs, AcceptOurs]);
}

#[gpui::test]
fn a_custom_text_is_typed_and_kept_for_the_next_view(cx: &mut TestAppContext) {
    let backend = backend();
    let host = Host::scripted(&backend, "/r");
    {
        let mut ui = show(&host, cx);
        ui.click("conflict-custom-0");
        ui.click("conflict-custom-text-0");
        ui.type_text("mine");
        settle(&mut ui);
        ui.cx.update(|window, _| window.remove_window());
        ui.settle();
    }
    let want = ConflictResolutionChoice::Custom("mine".into());
    assert_eq!(
        host.drafts.get("/r", "src/a.rs").unwrap().state.choices[0],
        want
    );
    let sent = backend.calls("preview_conflict");
    let last = &sent.last().unwrap()["document"]["segments"][0]["Conflict"]["resolution"];
    assert_eq!(*last, json!({ "Custom": "mine" }));
    // A new process reads the same settings.
    let again = super::Drafts::open(host.prefs.clone());
    assert_eq!(again.get("/r", "src/a.rs").unwrap().state.choices[0], want);
}

#[gpui::test]
fn a_changed_source_keeps_the_old_choices_apart(cx: &mut TestAppContext) {
    let backend = backend();
    let host = Host::scripted(&backend, "/r");
    let mut ui = show(&host, cx);
    ui.click("conflict-ours-0");
    backend.on("conflict_snapshot", snapshot("src/a.rs", "r2"));
    ui.click("conflict-refresh");
    assert!(ui.has("conflict-source-note"));
    ui.click("recovery");
    ui.click("recovery-file-src/a.rs");
    assert!(ui.has("recovery-text"));
    // Only the revision differs, so the choices fit.
    ui.click("recovery-reapply");
    let draft = host.drafts.get("/r", "src/a.rs").unwrap();
    assert_eq!(draft.state.choices[0], ConflictResolutionChoice::AcceptOurs);
    ui.click("recovery-discard");
    ui.click("dialog-confirm");
    assert!(host
        .drafts
        .get("/r", "src/a.rs")
        .unwrap()
        .recovery
        .is_empty());
}

#[gpui::test]
fn many_files_are_resolved_only_after_a_yes(cx: &mut TestAppContext) {
    let backend = backend();
    let mut ui = show(&Host::scripted(&backend, "/r"), cx);
    ui.click("bulk-selected-ours");
    assert!(!ui.has("dialog"));
    ui.click("bulk-pick-b.rs");
    ui.click("bulk-selected-ours");
    ui.click("dialog-cancel");
    assert!(backend.calls("bulk_resolve_conflicts").is_empty());
    let failed = BulkResolveFileError {
        path: "b.rs".into(),
        error: "busy".into(),
    };
    let outcome = BulkResolveConflictsOutcome {
        failed: vec![failed],
        ..Default::default()
    };
    backend.on("bulk_resolve_conflicts", Guarded::allowed(outcome));
    ui.click("bulk-selected-ours");
    ui.click("dialog-confirm");
    let calls = backend.calls("bulk_resolve_conflicts");
    assert_eq!((calls.len(), &calls[0]["paths"]), (1, &json!(["b.rs"])));
    assert!(ui.has("conflict-bulk-error") && !ui.has("conflict-bulk-note"));
}

#[gpui::test]
fn what_is_settled_by_rule_is_shown_before_it_is_staged(cx: &mut TestAppContext) {
    let backend = backend();
    let mut ui = show(&Host::scripted(&backend, "/r"), cx);
    let file = AutoResolveFileOutcome {
        file_path: "b.rs".into(),
        revision: "rb".into(),
        resolved: true,
        ..Default::default()
    };
    let preview = AutoResolveAllOutcome {
        total_conflicted: 2,
        resolved_count: 1,
        unresolved_count: 1,
        files: vec![file],
        ..Default::default()
    };
    backend.on("auto_resolve_all_conflicts", preview.clone());
    ui.click("conflict-auto-all");
    assert_eq!(
        backend.calls("auto_resolve_all_conflicts")[0]["request"]["apply"],
        false
    );
    backend.on(
        "auto_resolve_all_conflicts",
        AutoResolveAllOutcome {
            apply: true,
            ..preview
        },
    );
    ui.click("auto-all-apply");
    let calls = backend.calls("auto_resolve_all_conflicts");
    let want =
        json!({ "apply": true, "expected_revisions": [{ "file_path": "b.rs", "revision": "rb" }] });
    assert_eq!(calls[1]["request"], want);
    assert!(!ui.has("auto-all-apply"));
}

#[gpui::test]
fn a_failed_status_is_not_a_clean_repository(cx: &mut TestAppContext) {
    let backend = backend();
    backend.fail("status", "git is gone");
    let mut ui = show(&Host::scripted(&backend, "/r"), cx);
    assert!(ui.has("conflict-failed") && !ui.has("conflict-empty"));
    backend.on("status", Vec::<FileStatus>::new());
    ui.click("conflict-retry");
    assert!(ui.has("conflict-empty"));
}

#[gpui::test]
fn the_staged_result_is_reviewed_before_a_merge_goes_on(cx: &mut TestAppContext) {
    let backend = backend();
    let merge = RepoOperation {
        available: vec![OperationAction::Abort, OperationAction::Continue],
        ..Default::default()
    };
    let staged = FileStatus {
        path: "a.rs".into(),
        is_staged: true,
        ..Default::default()
    };
    let diff = DiffPayload {
        text: "+a\n".into(),
        truncated: true,
        ..Default::default()
    };
    backend
        .on("status", vec![staged])
        .on("repo_operation", Some(merge))
        .on("file_diff", diff);
    let mut ui = show(&Host::scripted(&backend, "/r"), cx);
    ui.click("staged-a.rs");
    assert!(ui.has("staged-text") && ui.has("staged-cut"));
    // Abort throws work away: the first press only arms it.
    backend.on("repo_operation_action", Guarded::allowed("done"));
    ui.click("operation-abort");
    assert!(ui.has("operation-consequence") && backend.calls("repo_operation_action").is_empty());
    ui.click("operation-abort");
    assert_eq!(backend.calls("repo_operation_action").len(), 1);
}

fn proposals(host: &Host, cx: &mut TestAppContext) -> Vec<String> {
    // The view before is gone by now, and its edits are still known.
    let host = host.clone();
    let ui: Ui<ProposalView, SurfaceEvent> = open(bind_keys, cx, |window, cx| {
        ProposalView::new(host, window, cx)
    });
    ui.view.read_with(ui.cx, |view, _| view.edited_files())
}

#[gpui::test]
fn a_proposal_lands_only_with_every_file_resolved(cx: &mut TestAppContext) {
    let backend = backend();
    let host = Host::scripted(&backend, "/r");
    backend.on(
        "load_conflict_proposal",
        proposal(vec![proposed("a"), proposed("b")]),
    );
    {
        let host = host.clone();
        let mut ui: Ui<ProposalView, SurfaceEvent> = open(bind_keys, cx, |window, cx| {
            ProposalView::new(host, window, cx)
        });
        ui.view
            .update_in(ui.cx, |view, window, cx| view.open("refs/x/1", window, cx));
        ui.settle();
        ui.click("conflict-theirs-0");
        ui.click("proposal-land");
        assert!(backend.calls("land_resolved_proposal").is_empty());
        ui.click("proposal-file-b");
        ui.click("proposal-ours");
        ui.click("proposal-file-a");
        ui.click("proposal-exit");
        // Leaving would lose the edits.
        ui.click("dialog-cancel");
        assert!(ui.has("proposal-snapshot"));
        ui.cx.update(|window, _| window.remove_window());
        ui.settle();
    }
    assert_eq!(proposals(&host, cx), ["a", "b"]);
    let host2 = host.clone();
    let mut ui: Ui<ProposalView, SurfaceEvent> = open(bind_keys, cx, |window, cx| {
        ProposalView::new(host2, window, cx)
    });
    backend
        .on(
            "build_resolved_proposal_tree",
            ResolvedProposalTree {
                tree_oid: "t1".into(),
                ..Default::default()
            },
        )
        .on(
            "land_resolved_proposal",
            ResolvedProposalLandOutcome {
                landed_oid: "c9".into(),
                ..Default::default()
            },
        );
    ui.click("proposal-build");
    assert!(ui.has("proposal-tree"));
    ui.click("proposal-land");
    let calls = backend.calls("land_resolved_proposal");
    assert_eq!(calls.len(), 1);
    let request = &calls[0]["request"];
    assert_eq!(
        (&request["tree_oid"], &request["target_branch"]),
        (&json!("t1"), &json!("main"))
    );
    assert_eq!(
        request["resolutions"][0]["choice"],
        json!({ "SessionChoice": { "Chunks": ["AcceptTheirs"] } })
    );
    assert_eq!(
        request["resolutions"][1]["choice"],
        json!({ "SessionChoice": "Ours" })
    );
    assert!(ui.has("proposal-landed"));
    assert!(host.drafts.unsaved("/r").is_empty());
}

#[gpui::test]
fn an_edit_drops_the_built_tree(cx: &mut TestAppContext) {
    let backend = backend();
    let host = Host::scripted(&backend, "/r");
    backend
        .on("load_conflict_proposal", proposal(vec![proposed("a")]))
        .on(
            "build_resolved_proposal_tree",
            ResolvedProposalTree::default(),
        );
    let mut ui: Ui<ProposalView, SurfaceEvent> = open(bind_keys, cx, |window, cx| {
        ProposalView::new(host, window, cx)
    });
    ui.view
        .update_in(ui.cx, |view, window, cx| view.open("refs/x/1", window, cx));
    ui.settle();
    ui.click("proposal-content");
    ui.click("proposal-load-ours");
    ui.click("proposal-build");
    assert!(ui.has("proposal-tree"));
    ui.click("proposal-text");
    ui.type_text("more");
    assert!(!ui.has("proposal-tree"));
    ui.view.update_in(ui.cx, |view, _, cx| view.show_end(cx));
    ui.settle();
    assert!(ui.has("result-text"));
}
