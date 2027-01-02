// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::sync::Arc;
use std::time::Duration;

use gpui::TestAppContext;
use serde_json::json;
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::{Destination, SurfaceEvent, ToastKind};

use super::model::tests::wt;
use super::WorktreesView;
use crate::backend::{Host, Scripted};
use crate::restack::tests::{plan, record, step};
use crate::wire::*;

fn list() -> Vec<WorktreeInfo> {
    vec![
        WorktreeInfo {
            is_main: true,
            path: "/r".into(),
            branch: Some("main".into()),
            ..wt("main")
        },
        WorktreeInfo {
            dirty_files: Some(3),
            ..wt("dirty")
        },
        WorktreeInfo {
            main_divergence: Some(WorktreeDivergence {
                ahead: 2,
                behind: 0,
            }),
            ..wt("clean")
        },
    ]
}

fn host() -> Arc<Scripted> {
    let host = Scripted::new();
    let branch = |name: &str| BranchInfo {
        name: name.into(),
        ..Default::default()
    };
    let main = BranchInfo {
        is_default: true,
        ..branch("main")
    };
    host.on("list_worktrees", list())
        .on(
            "list_branches",
            [main, branch("feat/clean"), branch("free")],
        )
        .on("github_context", GitHubContext::default())
        .on("task_view", TaskView::default())
        .on("worktree_task", None::<String>)
        .on("tool_config", ToolConfigView::default())
        .on("post_land_restacks", Vec::<RestackRecord>::new())
        .on("restack_unavailable", None::<String>)
        .on("land_queue_status", LandQueueStatusSnapshot::default())
        .on("list_submodules", SubmoduleList::default())
        .on("unsaved_files", Vec::<String>::new());
    host
}

fn show<'a>(
    host: &Arc<Scripted>,
    cx: &'a mut TestAppContext,
) -> Ui<'a, WorktreesView, SurfaceEvent> {
    let host = Host::scripted(host, "/r");
    open(super::bind_keys, cx, |window, cx| {
        WorktreesView::new(host, window, cx)
    })
}

fn reveal(ui: &mut Ui<WorktreesView, SurfaceEvent>, block: usize) {
    ui.update(|view, _, cx| {
        view.show(block);
        cx.notify();
    });
    ui.settle();
}

#[gpui::test]
fn a_failed_read_is_not_an_empty_list(cx: &mut TestAppContext) {
    let host = host();
    host.fail("list_worktrees", "git is not here");
    let mut ui = show(&host, cx);
    assert!(ui.has("worktrees-failed") && !ui.has("worktrees-empty"));
    host.on("list_worktrees", vec![list().remove(0)]);
    ui.click("worktrees-retry");
    assert!(!ui.has("worktrees-failed") && ui.has("worktrees-empty"));
}

#[gpui::test]
fn removing_takes_two_presses_and_names_the_cost(cx: &mut TestAppContext) {
    let host = host();
    host.on(
        "remove_worktree",
        json!({ "Ok": Guarded::allowed(WorktreeRemoval::default()) }),
    );
    let mut ui = show(&host, cx);
    ui.click("worktree-remove-dirty");
    assert!(ui.has("worktree-remove-note") && host.calls("remove_worktree").is_empty());
    assert_eq!(
        host.calls("list_submodules"),
        [json!({ "repo": "/w/dirty" })]
    );
    ui.click("worktree-remove-dirty");
    let want = json!({ "repo": "/r", "target_path": "/w/dirty", "force": true });
    assert_eq!(host.calls("remove_worktree"), [want]);
    assert!(ui
        .events()
        .contains(&SurfaceEvent::RepositoryChanged("/r".into())));
}

#[gpui::test]
fn an_armed_removal_ends_by_itself_and_with_a_changed_row(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = show(&host, cx);
    ui.click("worktree-remove-clean");
    assert!(ui.has("worktree-remove-note"));
    ui.cx.executor().advance_clock(Duration::from_secs(5));
    ui.settle();
    assert!(!ui.has("worktree-remove-note"));

    ui.click("worktree-remove-clean");
    let mut now = list();
    now[2].dirty_files = Some(1);
    host.on("list_worktrees", now);
    ui.click("worktrees-refresh");
    assert!(!ui.has("worktree-remove-note") && host.calls("remove_worktree").is_empty());
}

#[gpui::test]
fn a_failed_hook_offers_force_only_after_a_question(cx: &mut TestAppContext) {
    let host = host();
    host.on("remove_worktree", json!({ "Err": { "message": "exit 1" } }));
    let mut ui = show(&host, cx);
    ui.click("worktree-remove-clean");
    ui.click("worktree-remove-clean");
    assert_eq!(host.calls("remove_worktree")[0]["force"], json!(false));
    host.on(
        "remove_worktree",
        json!({ "Ok": Guarded::allowed(WorktreeRemoval::default()) }),
    );
    ui.click("dialog-confirm");
    assert_eq!(host.calls("remove_worktree")[1]["force"], json!(true));
    assert_eq!(host.calls("remove_worktree").len(), 2);
}

#[gpui::test]
fn a_merge_is_held_to_the_commit_the_row_showed(cx: &mut TestAppContext) {
    let host = host();
    let done = MergeTeardownResult {
        merged_branch: "feat/clean".into(),
        target_branch: "main".into(),
        worktree_removed: true,
        branch_deleted: true,
        auto_resolved: vec![AutoResolvedFile {
            path: "a.rs".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    host.on(
        "worktree_merge_teardown",
        json!({ "Ok": Guarded::allowed(done) }),
    );
    let mut ui = show(&host, cx);
    ui.click("worktree-merge-clean");
    ui.click("worktree-squash");
    assert!(host.calls("worktree_merge_teardown").is_empty());
    ui.click("worktree-merge-clean");
    let call = &host.calls("worktree_merge_teardown")[0];
    assert_eq!(call["expected_tip"], json!("abc1234"));
    assert_eq!(call["squash"], json!(true));
    assert_eq!(call["target_branch"], json!(null));
    assert!(ui.has("worktrees-merged"));
}

#[gpui::test]
fn a_refused_merge_says_why(cx: &mut TestAppContext) {
    let host = host();
    host.on(
        "worktree_merge_teardown",
        json!({ "Err": MergeTeardownError::Refused { message: "The branch moved.".into() } }),
    );
    let mut ui = show(&host, cx);
    ui.click("worktree-merge-clean");
    ui.click("worktree-merge-clean");
    assert!(ui.has("worktrees-problem"));
    let said = SurfaceEvent::error("Couldn't merge the worktree. The branch moved.");
    assert!(ui.events().contains(&said));
}

#[gpui::test]
fn a_new_worktree_takes_what_the_form_says(cx: &mut TestAppContext) {
    let host = host();
    let made = WorktreeCreated {
        hook_error: Some("exit 2".into()),
        ..Default::default()
    };
    host.on("add_worktree", Guarded::allowed(made))
        .on(
            "preview_worktree_hooks",
            WorktreeHooksPreview {
                file: ".gitpulse/hooks.json".into(),
                content: "{}".into(),
                ..Default::default()
            },
        )
        .on("approve_worktree_hooks", ());
    let mut ui = show(&host, cx);
    ui.click("worktrees-create");
    ui.click("worktree-add");
    assert!(host.calls("add_worktree").is_empty());
    ui.click("worktree-path");
    ui.type_text("/w/new");
    ui.click("worktree-branch");
    ui.type_text("fix");
    ui.click("worktree-hooks");
    ui.click("worktree-hooks-approve");
    assert_eq!(
        host.calls("approve_worktree_hooks")[0]["content"],
        json!("{}")
    );
    ui.click("worktree-add");
    let call = &host.calls("add_worktree")[0]["request"];
    assert_eq!(call["target_path"], json!("/w/new"));
    assert_eq!(call["new_branch"], json!("fix"));
    let flags = [
        "detach",
        "cow_caches",
        "seed_devmap",
        "zero_copy_devmap",
        "run_hooks",
    ];
    assert_eq!(
        flags.map(|flag| call[flag].as_bool().unwrap()),
        [false, true, true, false, true]
    );
    assert!(!ui.has("worktree-form"));
    let warned = |event: &SurfaceEvent| matches!(event, SurfaceEvent::Toast(toast) if toast.kind == ToastKind::Warning);
    assert!(ui.events().iter().any(warned));
}

#[gpui::test]
fn an_existing_branch_is_checked_out_and_a_held_one_cannot_be(cx: &mut TestAppContext) {
    let host = host();
    host.on("add_worktree", Guarded::allowed(WorktreeCreated::default()));
    let mut ui = show(&host, cx);
    ui.click("worktrees-create");
    ui.click("worktree-path");
    ui.type_text("/w/new");
    ui.click("worktree-existing");
    ui.click("worktree-existing-branch");
    // The free branch leads; the two that are held follow.
    ui.click("menu-row-1");
    assert!(ui.has("menu"));
    ui.click("menu-row-0");
    ui.click("worktree-add");
    let call = &host.calls("add_worktree")[0]["request"];
    assert_eq!(call["start_point"], json!("free"));
    assert_eq!(
        (&call["new_branch"], &call["detach"]),
        (&json!(null), &json!(false))
    );
}

#[gpui::test]
fn unsaved_edits_stop_a_move(cx: &mut TestAppContext) {
    let host = host();
    host.on("unsaved_files", ["src/x.ts"]);
    let moved = Relocation {
        moved: vec![MovedPlace {
            from: "/w/clean".into(),
            to: "/w/there".into(),
        }],
        ..Default::default()
    };
    host.on("move_worktree", Guarded::allowed(moved));
    let mut ui = show(&host, cx);
    ui.click("worktree-move-clean");
    ui.click("worktree-move-go");
    assert!(ui.has("worktrees-problem") && host.calls("move_worktree").is_empty());
    host.on("unsaved_files", Vec::<String>::new());
    ui.click("worktree-move-go");
    assert_eq!(
        host.calls("move_worktree")[0]["source_path"],
        json!("/w/clean")
    );
    assert!(!ui.has("worktree-move-go"));
}

#[gpui::test]
fn a_repair_names_the_folders_first(cx: &mut TestAppContext) {
    let host = host();
    let preview = RepairPreview {
        gets_git_file: vec!["/w/x".into()],
        ..Default::default()
    };
    host.on("worktree_repair_preview", preview)
        .on("repair_worktree", Guarded::allowed(Relocation::default()));
    let mut ui = show(&host, cx);
    ui.click("worktrees-repair");
    ui.click("dialog-cancel");
    assert!(host.calls("repair_worktree").is_empty());
    ui.click("worktrees-repair");
    ui.click("dialog-confirm");
    assert_eq!(
        host.calls("repair_worktree")[0]["gets_git_file"],
        json!(["/w/x"])
    );
}

#[gpui::test]
fn the_review_queue_steps_by_key(cx: &mut TestAppContext) {
    let host = host();
    host.on(
        "compare_diff",
        DiffPayload {
            text: "+a\n".into(),
            ..Default::default()
        },
    );
    let mut ui = show(&host, cx);
    ui.click("worktree-queue-next");
    let diff = Destination::Diff {
        repo: "/w/dirty".into(),
        commit: None,
        path: None,
        staged: false,
    };
    assert_eq!(ui.last_event(), Some(SurfaceEvent::Go(diff)));
    ui.keys("] l");
    let want = json!({
        "repo": "/w/clean", "from": "main", "to": "feat/clean", "file_path": null, "worktree_path": null
    });
    assert_eq!(host.calls("compare_diff"), [want]);
    assert!(ui.has("worktree-review"));
}

#[gpui::test]
fn landing_shows_its_plan_and_takes_two_presses(cx: &mut TestAppContext) {
    let host = host();
    let held = WorktreeMergeBatchOutcome {
        branch: "feat/clean".into(),
        error_code: Some("conflict".into()),
        proposal_ref: Some("refs/p/1".into()),
        ..Default::default()
    };
    let done = WorktreeMergeBatchResult {
        target_branch: "main".into(),
        outcomes: vec![held],
        restack_steps: vec![step("feat/up", "feat/clean")],
        ..Default::default()
    };
    host.on("worktree_merge_queue_plan", MergeQueuePlanReport::default())
        .on("worktree_merge_batch", done)
        .on("plan_restack", [plan("feat/up", "feat/clean")])
        .on("restack", Guarded::allowed(StackRestack::default()));
    let mut ui = show(&host, cx);
    ui.click("worktree-select-clean");
    ui.click("worktrees-land");
    assert!(ui.has("worktrees-plan") && ui.has("worktrees-land-confirm"));
    assert!(host.calls("worktree_merge_batch").is_empty());
    // A changed choice asks again.
    ui.click("worktrees-verify");
    assert!(!ui.has("worktrees-land-confirm"));
    ui.click("worktrees-land");
    ui.click("worktrees-land");
    let call = &host.calls("worktree_merge_batch")[0];
    assert_eq!(call["lanes"][0]["verify_in_scratch"], json!(false));
    assert_eq!(
        (&call["remove_worktrees"], &call["target_branch"]),
        (&json!(true), &json!(null))
    );
    assert!(ui.has("worktrees-resolve-feat/clean"));
    ui.click("restack-step-feat/up");
    assert_eq!(host.calls("plan_restack")[0]["above"], json!(false));
    ui.click("dialog-confirm");
    assert_eq!(host.calls("restack").len(), 1);
}

#[gpui::test]
fn an_interrupted_restack_is_said_and_can_be_kept(cx: &mut TestAppContext) {
    let host = host();
    let stopped = RestackRecord {
        interrupted: true,
        ..record("r1")
    };
    host.on("post_land_restacks", [stopped])
        .on("acknowledge_post_land_restack", ());
    let mut ui = show(&host, cx);
    ui.click("worktrees-keep-r1");
    assert_eq!(
        host.calls("acknowledge_post_land_restack")[0]["id"],
        json!("r1")
    );
}

#[gpui::test]
fn the_rules_switch_shows_what_was_saved(cx: &mut TestAppContext) {
    let host = host();
    host.on("set_auto_resolve_conflicts", false);
    let mut ui = show(&host, cx);
    ui.update(|view, _, cx| {
        view.show_rules();
        cx.notify();
    });
    ui.settle();
    ui.click("worktrees-rules");
    ui.click("worktrees-rules");
    // Declined both times, so both presses ask to turn it on.
    let asked = host.calls("set_auto_resolve_conflicts");
    assert_eq!(asked, [json!({ "on": true }), json!({ "on": true })]);
}

#[gpui::test]
fn a_binding_that_could_not_be_read_is_not_unbound(cx: &mut TestAppContext) {
    let host = host();
    let lease = TaskLease {
        task_id: "T-1".into(),
        owner: "me".into(),
        ..Default::default()
    };
    let tasks = TaskView {
        available: true,
        leases: vec![lease],
        ..Default::default()
    };
    host.on("task_view", tasks).fail("worktree_task", "locked");
    let mut ui = show(&host, cx);
    assert!(ui.has("worktree-task-unknown-clean") && !ui.has("worktree-bind-clean"));
    host.on("worktree_task", None::<String>)
        .on("bind_worktree_task", 1);
    ui.click("worktrees-refresh");
    reveal(&mut ui, 3);
    ui.click("worktree-bind-clean");
    ui.click("menu-row-0");
    assert_eq!(host.calls("bind_worktree_task")[0]["task_id"], json!("T-1"));
}

#[gpui::test]
fn a_name_is_offered_only_while_a_model_is_ready(cx: &mut TestAppContext) {
    let host = host();
    let idea = AiGeneration {
        text: "feat/pay".into(),
        warnings: vec!["Cut".into()],
        ..Default::default()
    };
    host.on("suggest_branch_name", idea)
        .on("create_branch", Guarded::allowed(()));
    let mut ui = show(&host, cx);
    ui.click("worktrees-create");
    assert!(!ui.has("worktree-idea"));
    let model = AiModel {
        model: Some("m".into()),
        ..Default::default()
    };
    ui.update(|view, _, cx| view.set_ai(Some(model), cx));
    ui.settle();
    ui.click("worktree-idea");
    assert_eq!(host.calls("suggest_branch_name")[0]["model"], json!("m"));
    assert!(ui.has("worktree-idea-warning-0"));
    ui.click("worktree-idea-use");
    assert!(host.calls("create_branch").is_empty());
    ui.click("worktree-idea-create");
    assert_eq!(
        host.calls("create_branch")[0]["branch_name"],
        json!("feat/pay")
    );
    assert!(!ui.has("worktree-idea-create"));
    host.fail("suggest_branch_name", "no server");
    ui.click("worktree-idea");
    assert!(ui.has("worktree-idea-failed"));
}
