// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! History, pressed and typed at as a person does.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{Modifiers, TestAppContext};
use waylode_gpui_history::backend::{Memory, MemoryBackend};
use waylode_gpui_history::model::lists::HistoryList;
use waylode_gpui_history::model::pull::PullRequestRead;
use waylode_gpui_history::model::review::{AiChoice, AiReadiness, AiRoute, AiTarget};
use waylode_gpui_history::view::{bind_keys, HistoryView};
use waylode_gpui_history::wire::*;
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::{Destination, MemoryPrefs, Prefs, SurfaceEvent, ToastKind};

type Screen<'a> = Ui<'a, HistoryView, SurfaceEvent>;

const COMMITS: usize = 40;

/// Forty commits on one line, `c00…` newest; `c03` is a merge.
fn id(at: usize) -> String {
    format!("c{at:02}{}", "0".repeat(37))
}

fn memory() -> Memory {
    let rows = (0..COMMITS)
        .map(|at| VisualCommitRow {
            id: id(at),
            parent_ids: if at + 1 < COMMITS {
                vec![id(at + 1)]
            } else {
                Vec::new()
            },
            summary: format!("fix: change number {at}"),
            author_name: if at % 2 == 0 { "Ada Byron" } else { "Alan" }.into(),
            author_email: format!("a{}@example.com", at % 2),
            timestamp: 1_788_696_000 - at as i64 * 3_600,
            active_lanes: vec![0],
            active_lane_colors: vec![0],
            connections: if at + 1 < COMMITS {
                vec![LaneConnection {
                    from_lane: 0,
                    to_lane: 0,
                    to_row_offset: 1,
                    is_merge: false,
                    color_index: 0,
                    is_dangling: false,
                }]
            } else {
                Vec::new()
            },
            is_root: at + 1 == COMMITS,
            is_mainline: true,
            ..Default::default()
        })
        .collect();
    let details = (0..COMMITS)
        .map(|at| {
            let details = CommitDetails {
                id: id(at),
                parent_ids: if at == 3 {
                    vec![id(4), id(9)]
                } else {
                    vec![id(at + 1)]
                },
                author_name: "Ada Byron".into(),
                summary: format!("fix: change number {at}"),
                body: "See [the notes](https://example.com/notes).".into(),
                changed_files: vec![
                    CommitFileChange {
                        path: "src/a.rs".into(),
                        status_code: "M".into(),
                        additions: 2,
                        deletions: 1,
                    },
                    CommitFileChange {
                        path: "gone.rs".into(),
                        status_code: "D".into(),
                        additions: 0,
                        deletions: 9,
                    },
                ],
                total_additions: 2,
                total_deletions: 10,
                ..Default::default()
            };
            (id(at), details)
        })
        .collect();
    let branch = |name: &str, tip: usize, is_current: bool| BranchInfo {
        name: name.into(),
        tip_commit_id: id(tip),
        is_current,
        is_default: is_current,
        ..Default::default()
    };
    Memory {
        graph: CommitGraphPayload {
            rows,
            head_id: Some(id(0)),
            refs: vec![RefDecoration {
                name: "main".into(),
                kind: RefKind::Local,
                commit_id: id(0),
                is_head: true,
                remote: None,
            }],
            ..Default::default()
        },
        details,
        diffs: HashMap::from([
            (id(0), diff("@@ -1 +1 @@\n-old\n+new")),
            (format!("{}:src/a.rs", id(0)), diff("@@ -1 +1 @@\n-a\n+b")),
        ]),
        branches: vec![branch("main", 0, true), branch("topic", 5, false)],
        reflogs: HashMap::from([
            (
                "HEAD".into(),
                vec![
                    entry(0, 0, "commit", "fix: change number 0"),
                    entry(1, 77, "reset", "moving to HEAD~1"),
                ],
            ),
            (
                "refs/heads/topic".into(),
                vec![entry(0, 5, "branch", "Created")],
            ),
        ]),
        ..Default::default()
    }
}

fn diff(text: &str) -> DiffPayload {
    DiffPayload {
        text: text.into(),
        ..Default::default()
    }
}

fn entry(at: usize, commit: usize, action: &str, message: &str) -> ReflogEntry {
    ReflogEntry {
        index: at,
        commit_id: id(commit),
        selector: format!("HEAD@{{{at}}}"),
        action: action.into(),
        message: message.into(),
        timestamp: 1_788_696_000,
    }
}

fn repo() -> PathBuf {
    PathBuf::from("/repo")
}

fn show(cx: &mut TestAppContext, memory: Memory) -> (Screen<'_>, Arc<MemoryBackend>) {
    show_with(cx, memory, MemoryPrefs::shared())
}

fn show_with(
    cx: &mut TestAppContext,
    memory: Memory,
    prefs: Arc<dyn Prefs>,
) -> (Screen<'_>, Arc<MemoryBackend>) {
    let backend = Arc::new(MemoryBackend::new(memory));
    let given = backend.clone();
    let mut ui = open(bind_keys, cx, move |window, cx| {
        HistoryView::new(given, prefs, window, cx)
    });
    ui.update(|view, window, cx| view.set_repository(Some(repo()), window, cx));
    (ui, backend)
}

fn current(ui: &mut Screen<'_>) -> Option<String> {
    ui.read(|view, _| view.current().map(str::to_string))
}

/// Lets a timer of the view pass.
fn wait(ui: &mut Screen<'_>, millis: u64) {
    ui.cx
        .executor()
        .advance_clock(Duration::from_millis(millis));
    ui.settle();
}

fn toast(ui: &Screen<'_>) -> (ToastKind, String) {
    ui.events()
        .iter()
        .rev()
        .find_map(|event| match event {
            SurfaceEvent::Toast(toast) => Some((toast.kind, toast.message.clone())),
            _ => None,
        })
        .expect("a toast")
}

fn changes(ui: &Screen<'_>) -> usize {
    let changed = SurfaceEvent::RepositoryChanged(repo());
    ui.events()
        .iter()
        .filter(|event| **event == changed)
        .count()
}

/// The row of a menu entry, found by pressing down from the first.
fn choose(ui: &mut Screen<'_>, row: usize) {
    assert!(ui.has("menu"), "a menu is open");
    ui.click(&format!("menu-row-{row}"));
}

#[gpui::test]
fn opens_on_the_newest_commit_and_shows_its_changes(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    assert!(ui.has("commit-0") && ui.has("commits") && ui.has("ref-0-0"));
    assert_eq!(current(&mut ui), Some(id(0)));
    assert_eq!(
        backend.calls_of("commit_graph"),
        [r#"commit_graph 5000 "" """#]
    );
    assert_eq!(backend.calls_of("commit_details").len(), 1);
    assert!(ui.has("commit-file-0") && ui.has("commit-file-1"));
    // A removed file has nothing to put back at this commit, only before it.
    assert!(ui.has("file-restore-at-0") && !ui.has("file-restore-at-1"));
    assert!(ui.has("file-restore-before-1"));
}

#[gpui::test]
fn a_failed_read_is_not_an_empty_history_and_can_be_tried_again(cx: &mut TestAppContext) {
    let mut broken = memory();
    broken
        .failures
        .insert("commit_graph", "not a repository".into());
    let (mut ui, backend) = show(cx, broken);
    assert!(ui.has("graph-failed") && !ui.has("graph-empty"));
    backend.change(|memory| memory.failures.clear());
    ui.click("graph-retry");
    assert!(ui.has("commit-0") && !ui.has("graph-failed"));
    // A later failure keeps the rows and says so.
    backend.change(|memory| {
        memory.failures.insert("commit_graph", "locked".into());
    });
    ui.update(|view, window, cx| view.reload(window, cx));
    assert!(ui.has("commit-0") && ui.has("graph-failed"));
}

#[gpui::test]
fn an_empty_repository_says_so(cx: &mut TestAppContext) {
    let (mut ui, _) = show(cx, Memory::default());
    assert!(ui.has("graph-empty") && !ui.has("commit-details"));
}

#[gpui::test]
fn arrow_keys_move_and_only_the_commit_rested_on_is_read(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.click("commit-0");
    let before = backend.calls_of("commit_details").len();
    ui.keys("j down down k");
    assert_eq!(current(&mut ui), Some(id(2)));
    assert!(ui.has("commit-card"), "the card follows the keyboard");
    assert_eq!(backend.calls_of("commit_details").len(), before);
    wait(&mut ui, 80);
    let read = backend.calls_of("commit_details");
    assert_eq!(read.len(), before + 1);
    assert!(read.last().unwrap().contains(&id(2)));
    ui.keys("end");
    assert_eq!(current(&mut ui), Some(id(COMMITS - 1)));
    assert!(ui.has(&format!("commit-{}", COMMITS - 1)), "scrolled to it");
    ui.keys("home escape");
    assert_eq!(current(&mut ui), Some(id(0)));
    assert!(!ui.has("commit-card"));
}

#[gpui::test]
fn typing_a_filter_reads_once_and_clearing_brings_everything_back(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.keys("secondary-f");
    ui.type_text("number");
    ui.type_text(" 7");
    assert_eq!(backend.calls_of("commit_graph").len(), 1, "still typing");
    wait(&mut ui, 250);
    assert_eq!(
        backend.calls_of("commit_graph")[1..],
        [r#"commit_graph 5000 "number 7" """#]
    );
    // The commit that was shown is filtered out: the newest match takes over.
    assert_eq!(current(&mut ui), Some(id(7)));
    assert!(ui.has("commit-3") && !ui.has("commit-4"));
    ui.type_text("nothing");
    wait(&mut ui, 250);
    assert!(ui.has("graph-empty") && !ui.has("commit-0"));
    ui.click("graph-clear");
    assert!(ui.has("commit-5"));
    assert_eq!(current(&mut ui), Some(id(0)));
}

#[gpui::test]
fn a_filter_that_fails_says_the_rows_are_for_the_last_one(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    backend.change(|memory| {
        memory.failures.insert("commit_graph", "bad regex".into());
    });
    ui.update(|view, window, cx| view.set_filter("grep:(", window, cx));
    assert!(ui.has("commit-0") && ui.has("graph-failed"));
}

#[gpui::test]
fn the_search_bar_writes_the_filter(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    let asked = |backend: &MemoryBackend| backend.calls_of("commit_graph").pop().unwrap();
    ui.click("grep-regex");
    assert!(asked(&backend).contains("grep-regex"));
    ui.click("grep-regex");
    assert_eq!(asked(&backend), r#"commit_graph 5000 "" """#);
    ui.click("history-pickaxe");
    ui.type_text("token x");
    ui.keys("enter");
    assert!(asked(&backend).contains("-S:"), "{}", asked(&backend));
    ui.click("pickaxe-regex");
    let now = asked(&backend);
    assert!(now.contains("-G:") && !now.contains("-S:"), "{now}");
    ui.click("history-pickaxe");
    ui.keys("escape");
    assert_eq!(asked(&backend), r#"commit_graph 5000 "" """#);
}

#[gpui::test]
fn a_branch_filter_shows_as_a_chip_that_clears_it(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.update(|view, window, cx| view.filter_branch(Some("topic".into()), window, cx));
    assert!(ui.has("history-branch"));
    assert_eq!(
        backend.calls_of("commit_graph")[1],
        r#"commit_graph 5000 "" "topic""#
    );
    ui.click("history-list-head-moves");
    assert!(ui.has("history-standing"));
    ui.click("history-standing");
    assert!(!ui.has("history-standing") && !ui.has("history-branch"));
    assert_eq!(
        backend.calls_of("commit_graph")[2],
        r#"commit_graph 5000 "" """#
    );
}

#[gpui::test]
fn older_history_loads_a_page_more(cx: &mut TestAppContext) {
    let mut long = memory();
    long.graph.has_more = true;
    let (mut ui, backend) = show(cx, long);
    ui.click("graph-older");
    assert!(backend.calls_of("commit_graph")[1].starts_with("commit_graph 15000"));
    assert!(ui.has("graph-older"));
}

#[gpui::test]
fn several_commits_are_picked_with_modifiers_and_replayed_oldest_first(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.click("commit-1");
    let at = ui.cx.debug_bounds("commit-4").unwrap().center();
    ui.cx.simulate_click(at, Modifiers::shift());
    ui.settle();
    assert!(ui.has("graph-chosen"));
    ui.right_click("commit-2");
    // Copy, copy, branch, move, reset, check out, cherry-pick.
    choose(&mut ui, 6);
    let want = [4, 3, 2, 1].map(id).join(",");
    assert_eq!(
        backend.calls_of("cherry_pick"),
        [format!("cherry_pick {want} false false None")]
    );
    assert!(!ui.has("graph-chosen"), "done with them");
    assert_eq!(changes(&ui), 1);
}

#[gpui::test]
fn the_keyboard_selects_a_range_and_opens_the_menu(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.click("commit-5");
    ui.keys("shift-down shift-down");
    assert!(ui.has("graph-chosen"));
    ui.keys("shift-f10");
    assert!(ui.has("menu"));
    ui.keys("escape escape");
    assert!(!ui.has("menu"));
    ui.keys("escape");
    assert!(!ui.has("graph-chosen"));
    assert!(backend.calls_of("revert").is_empty());
}

#[gpui::test]
fn a_merge_asks_which_parent_before_it_is_reverted(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.right_click("commit-3");
    choose(&mut ui, 8);
    assert!(ui.has("dialog") && backend.calls_of("revert").is_empty());
    ui.keys("backspace");
    ui.type_text("3");
    ui.keys("enter");
    assert!(ui.has("dialog-problem"));
    ui.keys("backspace");
    ui.type_text("2");
    ui.keys("enter");
    assert_eq!(
        backend.calls_of("revert"),
        [format!("revert {} false Some(2)", id(3))]
    );
}

#[gpui::test]
fn a_change_that_fails_says_why_and_reads_again(cx: &mut TestAppContext) {
    let mut broken = memory();
    broken
        .failures
        .insert("checkout_detached", "local changes\nwould be lost".into());
    let (mut ui, backend) = show(cx, broken);
    ui.right_click("commit-2");
    choose(&mut ui, 5);
    let (kind, said) = toast(&ui);
    assert_eq!(kind, ToastKind::Error);
    assert!(said.starts_with("Couldn't check out the commit"), "{said}");
    assert!(said.contains("Local changes would be lost"), "{said}");
    assert_eq!(backend.calls_of("checkout_detached").len(), 1);
    assert!(!ui.has("history-busy"));
}

#[gpui::test]
fn a_branch_is_created_at_the_commit_asked_about(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.click("commit-2");
    ui.click("commit-branch");
    ui.keys("enter");
    assert!(ui.has("dialog-problem"), "a branch needs a name");
    ui.type_text("feat/x");
    ui.keys("enter");
    assert_eq!(
        backend.calls_of("create_branch"),
        [format!("create_branch feat/x {}", id(2))]
    );
    assert_eq!(
        toast(&ui),
        (
            ToastKind::Success,
            "Created branch \"feat/x\" at c020000".into()
        )
    );
}

#[gpui::test]
fn a_moved_branch_can_be_put_back(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.right_click("commit-2");
    choose(&mut ui, 3);
    // The only branch that can move is filled in.
    ui.keys("enter");
    assert!(ui.has("dialog") && backend.calls_of("force_move_branch").is_empty());
    // A destructive question starts on Cancel.
    ui.click("dialog-confirm");
    assert!(ui.has("branch-moved"));
    ui.click("branch-moved-undo");
    assert!(!ui.has("branch-moved"));
    assert_eq!(
        backend.calls_of("force_move_branch"),
        [
            format!("force_move_branch topic {}", id(2)),
            format!("force_move_branch topic {}", id(5)),
        ]
    );
}

#[gpui::test]
fn a_reset_shows_what_leaves_and_uses_the_previewed_commit(cx: &mut TestAppContext) {
    let mut with = memory();
    with.reset = Some(ResetPreview {
        branch: Some("main".into()),
        head: id(0),
        target: id(2),
        leaving: Vec::new(),
        leaving_total: 2,
        unreachable_total: 0,
        gaining_total: 0,
    });
    let (mut ui, backend) = show(cx, with);
    ui.click("commit-2");
    ui.click("commit-reset");
    assert!(ui.has("dialog"));
    ui.keys("enter");
    assert!(!ui.has("dialog"), "Enter pressed Cancel");
    assert!(backend.calls_of("reset").is_empty());
    ui.click("commit-reset");
    ui.click("dialog-confirm");
    assert_eq!(backend.calls_of("reset"), [format!("reset Keep {}", id(2))]);
}

#[gpui::test]
fn a_restore_that_would_lose_work_asks_with_its_token(cx: &mut TestAppContext) {
    let mut with = memory();
    with.losses.insert(
        "src/a.rs".into(),
        RestoreLoss {
            path: "src/a.rs".into(),
            saved: false,
            tracked: true,
            ignored: false,
            token: "t1".into(),
        },
    );
    let (mut ui, backend) = show(cx, with);
    ui.click("file-restore-at-0");
    assert!(ui.has("dialog"));
    ui.click("dialog-confirm");
    assert_eq!(
        backend.calls_of("restore_file_from_commit"),
        [
            format!("restore_file_from_commit {} src/a.rs false None", id(0)),
            format!(
                "restore_file_from_commit {} src/a.rs false Some(\"t1\")",
                id(0)
            ),
        ]
    );
    assert_eq!(toast(&ui).1, "Restored src/a.rs from c000000");
}

#[gpui::test]
fn a_policy_warning_is_heard(cx: &mut TestAppContext) {
    let mut with = memory();
    with.policy.status = PolicyStatus::Warned;
    with.policy.reason = "main is protected".into();
    let (mut ui, _) = show(cx, with);
    ui.right_click("commit-2");
    choose(&mut ui, 5);
    assert_eq!(toast(&ui), (ToastKind::Warning, "main is protected".into()));
}

#[gpui::test]
fn the_author_filter_quotes_a_name_with_spaces(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.right_click("commit-0");
    choose(&mut ui, 10);
    assert_eq!(
        backend.calls_of("commit_graph").pop().unwrap(),
        r#"commit_graph 5000 "author:\"Ada Byron\"" """#
    );
}

#[gpui::test]
fn copies_the_hash_and_the_message(cx: &mut TestAppContext) {
    let (mut ui, _) = show(cx, memory());
    ui.click("commit-hash-3");
    let copied = |ui: &mut Screen<'_>| {
        ui.cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default()
    };
    assert_eq!(copied(&mut ui), id(3));
    assert_eq!(current(&mut ui), Some(id(0)), "copying does not select");
    ui.click("commit-copy");
    assert_eq!(copied(&mut ui), "fix: change number 0");
}

#[gpui::test]
fn a_folded_row_unfolds_where_it_is_pressed(cx: &mut TestAppContext) {
    let mut with = memory();
    with.graph.rows[2].supernode = Some(SupernodeMetadata {
        span_id: "span".into(),
        commit_count: 12,
        head_commit_id: id(2),
        tail_commit_id: id(8),
        kind: SupernodeKind::LinearRun,
    });
    with.graph.rows[4].collapsed_run = Some(CollapsedLinearRun {
        count: 9,
        start_id: id(5),
        end_id: id(13),
        end_timestamp: 0,
    });
    let (mut ui, backend) = show(cx, with);
    ui.click("commit-2");
    assert_eq!(backend.calls_of("commit_graph").len(), 2);
    assert_eq!(current(&mut ui), Some(id(0)), "it is no commit to select");
    ui.click("commit-run-4");
    assert_eq!(backend.calls_of("commit_graph").len(), 3);
    ui.right_click("commit-2");
    assert!(!ui.has("menu"), "and has no actions");
}

#[gpui::test]
fn the_lanes_answer_the_pointer(cx: &mut TestAppContext) {
    let (mut ui, _) = show(cx, memory());
    let lanes = ui.cx.debug_bounds("commit-lanes").unwrap();
    let row = ui.cx.debug_bounds("commit-3").unwrap();
    let at = gpui::point(lanes.left() + gpui::px(16.), row.center().y);
    ui.cx.simulate_mouse_move(at, None, Modifiers::default());
    ui.settle();
    assert!(ui.has("commit-card"));
    ui.cx.simulate_click(at, Modifiers::default());
    ui.settle();
    assert_eq!(current(&mut ui), Some(id(3)));
    ui.cx
        .simulate_mouse_move(row.center(), None, Modifiers::default());
    ui.settle();
    assert!(!ui.has("commit-card"));
}

#[gpui::test]
fn a_file_shows_its_own_changes_and_the_whole_commit_comes_back(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.click("commit-file-0");
    assert_eq!(
        backend.calls_of("commit_file_diff"),
        [format!("commit_file_diff {} src/a.rs false None", id(0))]
    );
    ui.click("diff-whole");
    assert_eq!(backend.calls_of("commit_diff").len(), 2);
    ui.click("commit-3");
    assert!(ui.has("diff-empty"), "an empty diff is said to be one");
    ui.click("commit-parent-2");
    assert_eq!(
        backend.calls_of("commit_diff").pop().unwrap(),
        format!("commit_diff {} false Some(2)", id(3))
    );
}

#[gpui::test]
fn details_that_cannot_be_read_say_so(cx: &mut TestAppContext) {
    let mut broken = memory();
    broken.failures.insert("commit_details", "gone".into());
    broken.failures.insert("commit_diff", "gone".into());
    let (mut ui, backend) = show(cx, broken);
    assert!(ui.has("commit-failed") && ui.has("diff-failed") && !ui.has("diff-empty"));
    backend.change(|memory| memory.failures.clear());
    ui.click("commit-retry");
    assert!(ui.has("commit-file-0") && !ui.has("commit-failed"));
}

#[gpui::test]
fn a_long_diff_offers_the_full_one(cx: &mut TestAppContext) {
    let mut long = memory();
    long.diffs.insert(id(0), diff(&"+line\n".repeat(2_500)));
    let (mut ui, _) = show(cx, long);
    ui.click("diff-open");
    assert_eq!(
        ui.last_event(),
        Some(SurfaceEvent::Go(Destination::Diff {
            repo: repo(),
            commit: Some(id(0)),
            path: None,
            staged: false,
        }))
    );
}

#[gpui::test]
fn the_pane_is_resized_by_key_and_remembered(cx: &mut TestAppContext) {
    let prefs = MemoryPrefs::shared();
    let (mut ui, _) = show_with(cx, memory(), prefs.clone());
    let height = |ui: &mut Screen<'_>| {
        ui.cx
            .debug_bounds("commit-details")
            .unwrap()
            .size
            .height
            .as_f32()
    };
    let before = height(&mut ui);
    ui.click("commit-pane-edge");
    ui.keys("up up");
    assert_eq!(height(&mut ui), before + 48.);
    assert_eq!(
        prefs.get::<f32>("history.commitPaneHeight"),
        Some(before + 48.)
    );
}

#[gpui::test]
fn heads_moves_reach_commits_the_graph_does_not_have(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.click("history-list-head-moves");
    assert!(ui.has("move-0") && ui.has("move-1"));
    assert_eq!(backend.calls_of("reflog"), ["reflog 200 HEAD"]);
    ui.click("move-1");
    assert_eq!(current(&mut ui), Some(id(77)));
    assert!(ui.has("commit-unlisted"));
    // It stays chosen when the graph is read again.
    ui.update(|view, window, cx| view.reload(window, cx));
    assert_eq!(current(&mut ui), Some(id(77)));
    ui.click("move-menu-1");
    choose(&mut ui, 2);
    ui.type_text("back");
    ui.keys("enter");
    assert_eq!(
        backend.calls_of("create_branch"),
        [format!("create_branch back {}", id(77))]
    );
}

#[gpui::test]
fn another_reference_never_shows_the_last_ones_moves(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.click("history-list-head-moves");
    ui.click("moves-reference");
    choose(&mut ui, 2);
    assert_eq!(
        backend.calls_of("reflog").pop().unwrap(),
        "reflog 200 refs/heads/topic"
    );
    assert!(ui.has("move-0") && !ui.has("move-1"));
    // A branch that is gone goes back to HEAD.
    backend.change(|memory| {
        memory.branches.pop();
    });
    ui.update(|view, window, cx| view.reload(window, cx));
    assert_eq!(backend.calls_of("reflog").pop().unwrap(), "reflog 200 HEAD");
}

#[gpui::test]
fn an_undo_is_reviewed_before_it_runs(cx: &mut TestAppContext) {
    let mut with = memory();
    with.snapshots = vec![OpSnapshotSummary {
        seq: 4,
        op_ref: "refs/gitpulse/ops/4".into(),
        command: "git reset".into(),
        refs: vec![OpRefEntry {
            refname: "refs/heads/main".into(),
            oid: id(1),
            current_oid: Some(id(0)),
        }],
        ..Default::default()
    }];
    let (mut ui, backend) = show(cx, with);
    ui.click("history-list-head-moves");
    ui.click("moves-agents");
    ui.click("op-review-4");
    assert!(ui.has("op-undo") && backend.calls_of("undo_op_snapshot").is_empty());
    ui.click("op-undo-discard");
    backend.change(|memory| {
        memory.failures.insert("undo_op_snapshot", "moved".into());
    });
    ui.click("op-undo-confirm");
    assert!(ui.has("op-undo-failed") && !ui.has("op-undo-done"));
    backend.change(|memory| memory.failures.clear());
    ui.click("op-undo-confirm");
    assert!(ui.has("op-undo-done") && !ui.has("op-undo"));
    assert_eq!(
        backend.calls_of("undo_op_snapshot"),
        ["undo_op_snapshot 4 true"; 2]
    );
}

fn suspects() -> CodeintelSuspectsPayload {
    CodeintelSuspectsPayload {
        response: SuspectsResponse {
            available: true,
            items: vec![CodeintelSuspect {
                commit: id(6),
                author: "Ada Byron".into(),
                author_time: 1_788_696_000,
                evidence: "body_changed".into(),
                score: 9,
                nearest_distance: 1,
                touched: Vec::new(),
            }],
            total: 1,
            shown: 1,
            ..Default::default()
        },
        scope: None,
    }
}

#[gpui::test]
fn suspects_since_a_commit_marks_what_it_finds_everywhere(cx: &mut TestAppContext) {
    let mut with = memory();
    with.suspects = Some(suspects());
    let (mut ui, backend) = show(cx, with);
    ui.click("commit-4");
    ui.click("commit-suspects");
    assert!(ui.has("suspects-none"));
    // The symptom has the keyboard.
    ui.type_text("parser::run");
    ui.keys("enter");
    assert_eq!(
        backend.calls_of("suspects"),
        [format!("suspects parser::run {} 3", id(4))]
    );
    ui.click("suspect-row-1");
    assert_eq!(current(&mut ui), Some(id(6)));
    assert!(ui.has("commit-verdict"));
    ui.click("history-list-commits");
    assert!(ui.has("commit-verdict"));
}

#[gpui::test]
fn no_code_map_is_not_an_absence_of_suspects(cx: &mut TestAppContext) {
    let mut with = memory();
    let mut answer = suspects();
    answer.response = SuspectsResponse {
        available: false,
        reason: Some("no index".into()),
        ..Default::default()
    };
    with.suspects = Some(answer);
    let (mut ui, backend) = show(cx, with);
    ui.update(|view, window, cx| view.ask_about("x", window, cx));
    assert!(ui.has("suspects-unavailable") && !ui.has("suspects-empty"));
    backend.change(|memory| memory.suspects = None);
    ui.click("suspects-rank");
    assert!(ui.has("suspects-failed") && !ui.has("suspects-unavailable"));
}

fn generation() -> AiGeneration {
    AiGeneration {
        text: "It fixes things.".into(),
        model: "m1".into(),
        ..Default::default()
    }
}

#[gpui::test]
fn a_cloud_review_asks_each_time_and_names_the_model(cx: &mut TestAppContext) {
    let mut with = memory();
    with.review = Some(AiReview {
        summary: "Fine".into(),
        findings: Vec::new(),
        generation: generation(),
        skipped_files: Vec::new(),
        skipped_total: 0,
        unparsed: false,
    });
    let (mut ui, backend) = show(cx, with);
    ui.click("ai-review-start");
    assert!(backend.calls_of("ai_review").is_empty(), "no model yet");
    ui.update(|view, _, cx| {
        let ready = AiReadiness {
            ready: true,
            target: AiTarget::Cloud,
            via: AiRoute::Manvi,
            model: "m1".into(),
            reason: String::new(),
        };
        view.set_ai(ready, AiChoice::default(), cx);
    });
    for _ in 0..2 {
        ui.click("ai-review-start");
        assert!(ui.has("dialog"));
        ui.click("dialog-confirm");
    }
    assert!(ui.has("ai-review-result"));
    let calls = backend.calls_of("ai_review");
    assert_eq!(calls.len(), 2);
    assert!(calls[0].contains(r#"Some("m1")"#) && calls[0].contains(&id(0)));
}

#[gpui::test]
fn an_explanation_belongs_to_its_commit(cx: &mut TestAppContext) {
    let mut with = memory();
    with.generation = Some(generation());
    let (mut ui, _) = show(cx, with);
    ui.update(|view, _, cx| {
        let ready = AiReadiness {
            ready: true,
            ..Default::default()
        };
        view.set_ai(ready, AiChoice::default(), cx);
    });
    ui.click("commit-explain");
    assert!(ui.has("commit-explanation"));
    ui.click("commit-1");
    assert!(!ui.has("commit-explanation"));
}

#[gpui::test]
fn a_pull_request_of_the_commit_is_opened(cx: &mut TestAppContext) {
    let (mut ui, _) = show(cx, memory());
    ui.update(|view, _, cx| {
        let read = PullRequestRead {
            prs: vec![PullRequestInfo {
                number: 12,
                head_oid: id(0),
                ..Default::default()
            }],
            ..Default::default()
        };
        view.set_pull_requests(Some(read), cx);
    });
    ui.click("commit-pull");
    assert_eq!(
        ui.last_event(),
        Some(SurfaceEvent::Go(Destination::PullRequest {
            repo: repo(),
            number: 12
        }))
    );
}

#[gpui::test]
fn a_tag_is_checked_when_asked(cx: &mut TestAppContext) {
    let mut with = memory();
    with.tags = vec![TagInfo {
        name: "v1".into(),
        commit_id: id(0),
        ..Default::default()
    }];
    let (mut ui, backend) = show(cx, with);
    assert!(backend.calls_of("verify_tag_signature").is_empty());
    ui.click("commit-tag-v1");
    assert_eq!(
        backend.calls_of("verify_tag_signature"),
        ["verify_tag_signature v1"]
    );
    assert_eq!(toast(&ui).0, ToastKind::Error);
}

#[gpui::test]
fn graph_options_are_kept(cx: &mut TestAppContext) {
    let prefs = MemoryPrefs::shared();
    let (mut ui, backend) = show_with(cx, memory(), prefs.clone());
    ui.click("history-options");
    choose(&mut ui, 1);
    assert_eq!(backend.calls_of("commit_graph").len(), 1, "only drawing");
    ui.click("history-options");
    choose(&mut ui, 6);
    assert_eq!(backend.calls_of("commit_graph").len(), 2);
    let kept: waylode_gpui_history::view::Options = prefs.get("history.options").unwrap();
    assert_eq!(kept, ui.read(|view, _| view.options()));
    assert_eq!(kept.order, GraphOrder::MainlineFirst);
}

#[gpui::test]
fn a_notice_offers_its_remedy(cx: &mut TestAppContext) {
    let mut with = memory();
    with.graph.notices = vec![
        "Labels are capped to 64.".into(),
        "Other refs exist.".into(),
    ];
    let (mut ui, backend) = show(cx, with);
    ui.click("graph-notices-open");
    ui.click("graph-all-branches");
    assert_eq!(backend.calls_of("commit_graph").len(), 2);
    assert!(!ui.has("graph-all-branches"));
    ui.click("graph-settings");
    assert_eq!(
        ui.last_event(),
        Some(SurfaceEvent::Go(Destination::Settings { section: None }))
    );
}

fn with_plan() -> Memory {
    let mut with = memory();
    let commit = |at: usize, summary: &str| RebaseRangeCommit {
        id: id(at),
        summary: summary.into(),
    };
    with.rebase.insert(
        "main".into(),
        vec![commit(2, "one"), commit(1, "two"), commit(0, "fixup! one")],
    );
    with.rebase
        .insert("topic".into(), vec![commit(0, "fixup! one")]);
    with
}

#[gpui::test]
fn a_rebase_runs_the_plan_as_arranged(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, with_plan());
    ui.click("history-rebase");
    assert!(ui.has("rebase-row-2"));
    ui.click("rebase-autosquash");
    ui.click("rebase-down-0");
    // Folding now comes first, which Git refuses, so Start is off.
    assert!(ui.has("rebase-problem"));
    ui.click("rebase-start");
    assert!(backend.calls_of("rebase_interactive").is_empty());
    ui.keys("alt-up");
    assert!(!ui.has("rebase-problem"));
    ui.click("rebase-action-2");
    choose(&mut ui, 1);
    ui.click(&format!("rebase-message-{}", id(1)));
    ui.keys("end");
    ui.type_text(" better");
    ui.click("rebase-update-refs");
    ui.click("rebase-start");
    assert_eq!(
        backend.calls_of("rebase_interactive"),
        [format!(
            "rebase_interactive main {}=Pick,{}=Fixup,{}=Reword(\"two better\") true",
            id(2),
            id(0),
            id(1)
        )]
    );
    assert!(!ui.has("rebase"));
    assert_eq!(changes(&ui), 1);
}

#[gpui::test]
fn another_target_does_not_take_an_edited_plan_away(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, with_plan());
    ui.click("history-rebase");
    ui.click("rebase-down-0");
    ui.click("rebase-branches");
    choose(&mut ui, 1);
    assert!(ui.has("rebase-pending") && ui.has("rebase-row-2"));
    ui.click("rebase-keep");
    assert!(!ui.has("rebase-pending"));
    ui.click("rebase-branches");
    choose(&mut ui, 1);
    ui.click("rebase-discard");
    assert!(ui.has("rebase-row-0") && !ui.has("rebase-row-1"));
    assert_eq!(
        backend.calls_of("list_rebase_commits"),
        ["list_rebase_commits main", "list_rebase_commits topic"]
    );
}

#[gpui::test]
fn a_plan_over_changed_commits_cannot_start(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, with_plan());
    ui.click("history-rebase");
    ui.update(|view, window, cx| view.reload(window, cx));
    assert!(!ui.has("rebase-stale"), "the same commits");
    backend.change(|memory| {
        memory.rebase.get_mut("main").unwrap().pop();
    });
    ui.update(|view, window, cx| view.reload(window, cx));
    assert!(ui.has("rebase-stale"));
    ui.click("rebase-start");
    assert!(backend.calls_of("rebase_interactive").is_empty());
    ui.keys("escape");
    assert!(!ui.has("rebase"));
}

#[gpui::test]
fn a_rebase_that_fails_keeps_the_plan(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, with_plan());
    backend.change(|memory| {
        memory
            .failures
            .insert("rebase_interactive", "dirty worktree".into());
    });
    ui.click("history-rebase");
    ui.click("rebase-action-0");
    choose(&mut ui, 2);
    ui.click("rebase-start");
    assert!(ui.has("rebase-failed") && ui.has("rebase-row-2"));
    backend.change(|memory| {
        memory.failures.clear();
        memory.rebase_outcome = RebaseOutcome {
            status: RebaseOutcomeStatus::Paused,
            detail: Some("Edit c02.".into()),
            ..Default::default()
        };
    });
    ui.click("rebase-start");
    assert_eq!(
        toast(&ui),
        (ToastKind::Warning, "The rebase stopped. Edit c02.".into())
    );
}

#[gpui::test]
fn another_repository_starts_clean(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.update(|view, window, cx| {
        view.show_list(HistoryList::Moves, window, cx);
        view.set_filter("number 7", window, cx);
        view.set_repository(Some("/other".into()), window, cx);
    });
    assert_eq!(
        backend
            .calls_of("commit_graph")
            .iter()
            .filter(|call| call.contains("number 7"))
            .count(),
        1
    );
    // The late answer for the first repository did not land here.
    assert_eq!(current(&mut ui), Some(id(0)));
    assert!(ui.has("move-0"));
    ui.click("history-list-commits");
    assert!(ui.has("commit-5"));
    ui.update(|view, window, cx| view.set_repository(None, window, cx));
    assert!(ui.has("history-none") && !ui.has("commit-details"));
}

/// The third commit sits on a lane far to the right.
fn wide() -> Memory {
    let mut with = memory();
    let row = &mut with.graph.rows[2];
    row.lane = 60;
    row.active_lanes = vec![0, 60];
    row.active_lane_colors = vec![0, 4];
    row.is_merge = true;
    row.connections = vec![LaneConnection {
        from_lane: 60,
        to_lane: 0,
        to_row_offset: 2,
        is_merge: false,
        color_index: 4,
        is_dangling: false,
    }];
    with
}

#[gpui::test]
fn lanes_that_do_not_fit_are_reached_by_key_and_by_dragging(cx: &mut TestAppContext) {
    let (mut ui, _) = show(cx, wide());
    let over_last_lane = |ui: &mut Screen<'_>| {
        let lanes = ui.cx.debug_bounds("commit-lanes").unwrap();
        let row = ui.cx.debug_bounds("commit-2").unwrap();
        let at = gpui::point(lanes.right() - gpui::px(50.), row.center().y);
        ui.cx.simulate_mouse_move(at, None, Modifiers::default());
        ui.settle();
        ui.has("commit-card")
    };
    assert!(!over_last_lane(&mut ui));
    ui.click("commit-5");
    ui.keys(&"right ".repeat(30));
    assert!(over_last_lane(&mut ui));
    ui.keys(&"left ".repeat(30));
    assert!(!over_last_lane(&mut ui));
    let lanes = ui.cx.debug_bounds("commit-lanes").unwrap();
    let before = current(&mut ui);
    for _ in 0..8 {
        let from = lanes.center() + gpui::point(gpui::px(190.), gpui::px(0.));
        let to = from - gpui::point(gpui::px(380.), gpui::px(0.));
        let left = gpui::MouseButton::Left;
        ui.cx.simulate_mouse_down(from, left, Modifiers::default());
        ui.cx.simulate_mouse_move(to, left, Modifiers::default());
        ui.cx.simulate_mouse_up(to, left, Modifiers::default());
        ui.settle();
    }
    assert!(over_last_lane(&mut ui));
    assert_eq!(current(&mut ui), before, "a drag is not a click");
}

#[gpui::test]
fn the_pane_edge_is_dragged(cx: &mut TestAppContext) {
    let prefs = MemoryPrefs::shared();
    let (mut ui, _) = show_with(cx, memory(), prefs.clone());
    let edge = ui.cx.debug_bounds("commit-pane-edge").unwrap().center();
    let left = gpui::MouseButton::Left;
    ui.cx.simulate_mouse_down(edge, left, Modifiers::default());
    for up in [10., 40., 80.] {
        let to = edge - gpui::point(gpui::px(0.), gpui::px(up));
        ui.cx.simulate_mouse_move(to, left, Modifiers::default());
    }
    let to = edge - gpui::point(gpui::px(0.), gpui::px(80.));
    ui.cx.simulate_mouse_up(to, left, Modifiers::default());
    ui.settle();
    let now = ui.cx.debug_bounds("commit-pane-edge").unwrap().center();
    assert!((edge.y - now.y - gpui::px(80.)).abs() < gpui::px(6.));
    assert!(prefs.get::<f32>("history.commitPaneHeight").is_some());
}

#[gpui::test]
fn a_held_change_cannot_be_started_twice(cx: &mut TestAppContext) {
    let (mut ui, backend) = show(cx, memory());
    ui.click("commit-branch");
    ui.type_text("x");
    // Two answers before the first one is carried out.
    ui.cx.simulate_keystrokes("enter enter");
    ui.settle();
    assert_eq!(backend.calls_of("create_branch").len(), 1);
}
