// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Code page through its real mouse and keyboard paths.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use gpui::{App, TestAppContext};
use waylode_gpui_files::backend::FilesBackend;
use waylode_gpui_files::memory::MemoryBackend;
use waylode_gpui_files::model::formats::PreviewMode;
use waylode_gpui_files::view::{bind_keys, FilesView};
use waylode_gpui_files::wire::{BlameLine, FileStatus};
use waylode_gpui_views::explorer;
use waylode_gpui_views::explorer::backend::{FileChange, PatchText};
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::{Destination, MemoryPrefs, Prefs, SurfaceEvent};

const ROOT: &str = "/work/repo";

type Page<'a> = Ui<'a, FilesView, SurfaceEvent>;

fn host() -> MemoryBackend {
    MemoryBackend::new(
        ROOT,
        [
            ("README.md", "# Waylode\n\nHello [main](src/main.rs).\n"),
            ("data.csv", "name,size\nalpha,2\nbeta,10\n"),
            ("notes.txt", "one\ntwo\nthree\n"),
            ("settings.json", "{\"theme\": \"dark\"}\n"),
            ("src/lib.rs", "pub fn two() -> u8 {\n    2\n}\n"),
            ("src/main.rs", "fn main() {\n    two();\n}\n"),
        ],
    )
}

fn keys(cx: &mut App) {
    explorer::bind_keys(cx);
    bind_keys(cx);
}

fn page<'a>(host: &MemoryBackend, cx: &'a mut TestAppContext) -> Page<'a> {
    page_with(host, MemoryPrefs::shared(), cx)
}

fn page_with<'a>(
    host: &MemoryBackend,
    prefs: Arc<dyn Prefs>,
    cx: &'a mut TestAppContext,
) -> Page<'a> {
    let files: Arc<dyn FilesBackend> = Arc::new(host.clone());
    open(keys, cx, move |window, cx| {
        FilesView::new(files, prefs, PathBuf::from(ROOT), window, cx)
    })
}

fn show(ui: &mut Page, path: &str) {
    let path = path.to_string();
    ui.update(|view, window, cx| view.open_file(&path, None, window, cx));
}

/// Types at the start of the open file.
fn draft(ui: &mut Page, text: &str) {
    ui.click("code-editor");
    ui.keys("secondary-home");
    ui.type_text(text);
}

fn status(path: &str, code: &str) -> FileStatus {
    FileStatus {
        path: path.into(),
        status_code: code.into(),
        is_staged: !code.starts_with([' ', '?']),
        additions: 3,
        deletions: 1,
        ..Default::default()
    }
}

fn toasts(ui: &Page) -> Vec<String> {
    let text = |event: SurfaceEvent| match event {
        SurfaceEvent::Toast(toast) => Some(toast.message.to_string()),
        _ => None,
    };
    ui.events().into_iter().filter_map(text).collect()
}

fn tabs(ui: &mut Page) -> Vec<Vec<String>> {
    ui.read(|view, cx| {
        let groups = view.area().read(cx).groups().groups();
        let paths = |it: &waylode_explorer::groups::EditorGroup| {
            it.tabs().iter().map(|it| it.key.path.clone()).collect()
        };
        groups.iter().map(paths).collect()
    })
}

fn has_call(calls: &[String], call: &str) -> bool {
    calls.iter().any(|it| it == call)
}

#[gpui::test]
fn a_click_previews_and_a_double_click_pins(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    assert!(ui.has("no-file"));
    ui.click("tree-notes.txt");
    assert!(ui.has("tab-file-notes.txt"));
    ui.click("tree-data.csv");
    assert_eq!(tabs(&mut ui), [["data.csv"]]);
    ui.click("tab-file-data.csv");
    let at = ui.cx.debug_bounds("tab-file-data.csv").unwrap().center();
    ui.cx.simulate_event(gpui::MouseDownEvent {
        position: at,
        button: gpui::MouseButton::Left,
        modifiers: Default::default(),
        click_count: 2,
        first_mouse: false,
    });
    ui.cx.simulate_event(gpui::MouseUpEvent {
        position: at,
        button: gpui::MouseButton::Left,
        modifiers: Default::default(),
        click_count: 2,
    });
    ui.settle();
    ui.click("tree-notes.txt");
    assert_eq!(tabs(&mut ui), [["data.csv", "notes.txt"]]);
}

#[gpui::test]
fn a_list_that_cannot_be_read_says_so(cx: &mut TestAppContext) {
    let host = host();
    host.fail("list_repo_files", Some("the disk is gone"));
    let mut ui = page(&host, cx);
    assert!(ui.has("files-retry"));
    host.fail("list_repo_files", None);
    ui.click("files-retry");
    assert!(ui.has("tree-notes.txt"));
}

#[gpui::test]
fn a_draft_is_saved_from_the_keyboard(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    draft(&mut ui, "zero ");
    host.take_calls();
    ui.keys("secondary-s");
    assert_eq!(
        host.file(ROOT, "notes.txt").unwrap(),
        "zero one\ntwo\nthree\n"
    );
    assert!(has_call(&host.take_calls(), "save notes.txt"));
    let changed = SurfaceEvent::RepositoryChanged(PathBuf::from(ROOT));
    assert!(ui.events().contains(&changed));
    assert!(ui.read(|view, cx| view.drafts(cx)).is_empty());
}

#[gpui::test]
fn a_refused_save_keeps_the_draft_and_says_why(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    draft(&mut ui, "zero ");
    host.fail("save", Some("the disk is full"));
    ui.keys("secondary-s");
    assert_eq!(ui.read(|view, cx| view.drafts(cx)), ["notes.txt"]);
    let why = ui.read(|view, cx| {
        let document = view.area().read(cx).document("notes.txt").unwrap();
        document.read(cx).save_error().map(str::to_string)
    });
    assert!(why.unwrap().contains("the disk is full"));
    assert_eq!(host.file(ROOT, "notes.txt").unwrap(), "one\ntwo\nthree\n");
}

#[gpui::test]
fn a_file_changed_on_disk_is_not_overwritten_unasked(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    draft(&mut ui, "mine ");
    host.write(ROOT, "notes.txt", "theirs\n");
    ui.keys("secondary-s");
    assert_eq!(host.file(ROOT, "notes.txt").unwrap(), "theirs\n");
    assert!(ui.has("editor-conflict"));
    ui.click("conflict-compare");
    assert!(ui.has("conflict-sides"));
    ui.click("conflict-overwrite");
    assert_eq!(
        host.file(ROOT, "notes.txt").unwrap(),
        "mine one\ntwo\nthree\n"
    );
    assert!(!ui.has("editor-conflict"));
}

#[gpui::test]
fn reloading_asks_before_it_drops_a_draft(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    draft(&mut ui, "mine ");
    host.write(ROOT, "notes.txt", "theirs\n");
    ui.keys("secondary-s");
    ui.click("conflict-reload");
    assert!(ui.has("dialog"));
    ui.click("dialog-cancel");
    assert_eq!(ui.read(|view, cx| view.drafts(cx)), ["notes.txt"]);
    ui.click("conflict-reload");
    ui.click("dialog-confirm");
    assert!(ui.read(|view, cx| view.drafts(cx)).is_empty());
    let text = ui.read(|view, cx| {
        let document = view.area().read(cx).document("notes.txt").unwrap();
        document.read(cx).buffer().unwrap().text()
    });
    assert_eq!(text, "theirs\n");
}

#[gpui::test]
fn closing_a_draft_asks_and_escape_keeps_it(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    draft(&mut ui, "x");
    ui.keys("secondary-w");
    assert!(ui.has("dialog"));
    ui.keys("escape");
    assert!(!ui.has("dialog"));
    assert_eq!(tabs(&mut ui), [["notes.txt"]]);
    ui.click("tab-close-file-notes.txt");
    ui.click("dialog-confirm");
    assert!(ui.has("no-file"));
    assert_eq!(host.file(ROOT, "notes.txt").unwrap(), "one\ntwo\nthree\n");
}

#[gpui::test]
fn a_preview_tab_with_a_draft_is_not_reused(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    ui.click("tree-notes.txt");
    draft(&mut ui, "x");
    ui.click("tree-data.csv");
    assert_eq!(tabs(&mut ui), [["notes.txt", "data.csv"]]);
}

#[gpui::test]
fn tabs_move_split_and_come_back(cx: &mut TestAppContext) {
    let host = host();
    let prefs = MemoryPrefs::shared();
    let mut ui = page_with(&host, prefs.clone(), cx);
    ui.update(|view, _, cx| view.toggle(waylode_gpui_files::model::layout::SidePane::Tree, cx));
    for path in ["notes.txt", "data.csv"] {
        show(&mut ui, path);
        let selector = format!("tab-file-{path}");
        ui.right_click(&selector);
        // Pin is the seventh row.
        ui.click("menu-row-6");
    }
    assert_eq!(tabs(&mut ui), [["notes.txt", "data.csv"]]);
    ui.click("tab-file-data.csv");
    ui.keys("alt-shift-left");
    assert_eq!(tabs(&mut ui), [["data.csv", "notes.txt"]]);
    ui.click("split-1");
    assert_eq!(tabs(&mut ui).len(), 2);
    assert!(ui.has("group-divider-0"));
    let kept: Option<serde_json::Value> = prefs.get("gitpulse_editor_tabs_v1");
    assert!(kept.unwrap().to_string().contains("data.csv"));
    drop(ui);

    let mut again = page_with(&host, prefs, cx);
    assert_eq!(tabs(&mut again).len(), 2);
    assert_eq!(tabs(&mut again)[0], ["data.csv", "notes.txt"]);
}

#[gpui::test]
fn a_closed_tab_reopens(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    ui.click("tab-file-notes.txt");
    ui.keys("delete");
    assert!(ui.has("no-file"));
    ui.keys("alt-shift-t");
    assert_eq!(tabs(&mut ui), [["notes.txt"]]);
}

#[gpui::test]
fn a_new_file_is_made_once_and_opened(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    ui.click("files-new");
    ui.type_text("plan.md");
    host.take_calls();
    ui.keys("enter enter");
    let calls = host.take_calls();
    let made = calls.iter().filter(|it| *it == "create_file plan.md");
    assert_eq!(made.count(), 1);
    assert_eq!(tabs(&mut ui), [["plan.md"]]);
    assert!(ui.has("tree-plan.md"));
}

#[gpui::test]
fn a_failed_new_file_is_told(cx: &mut TestAppContext) {
    let host = host();
    host.fail("create_file", Some("the policy says no"));
    let mut ui = page(&host, cx);
    ui.click("files-new");
    ui.type_text("plan.md");
    ui.keys("enter");
    assert!(toasts(&ui)
        .iter()
        .any(|it| it.contains("the policy says no")));
    assert!(ui.has("no-file"));
}

#[gpui::test]
fn a_moved_file_takes_its_tab_and_draft_along(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    draft(&mut ui, "mine ");
    ui.update(|view, window, cx| {
        let actions = view.actions().clone();
        actions.update(cx, |it, cx| it.ask_move("notes.txt", false, window, cx));
    });
    ui.keys("secondary-a");
    ui.type_text("kept.txt");
    ui.keys("enter");
    assert!(host.file(ROOT, "notes.txt").is_none());
    assert_eq!(tabs(&mut ui), [["kept.txt"]]);
    assert_eq!(ui.read(|view, cx| view.drafts(cx)), ["kept.txt"]);
    ui.keys("secondary-s");
    assert!(host.file(ROOT, "kept.txt").unwrap().starts_with("mine one"));
}

#[gpui::test]
fn a_delete_asks_and_closes_the_tab(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    let ask = |ui: &mut Page| {
        ui.update(|view, window, cx| {
            let actions = view.actions().clone();
            actions.update(cx, |it, cx| it.ask_delete("notes.txt", false, window, cx));
        });
    };
    ask(&mut ui);
    ui.click("dialog-cancel");
    assert!(host.file(ROOT, "notes.txt").is_some());
    ask(&mut ui);
    ui.click("dialog-confirm");
    assert!(host.file(ROOT, "notes.txt").is_none());
    assert!(ui.has("no-file"));
}

#[gpui::test]
fn contents_are_searched_and_a_hit_opens_its_line(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    ui.keys("secondary-shift-f");
    ui.type_text("two()");
    ui.keys("enter");
    assert!(ui.has("search-summary"));
    let hits = ui.read(|view, cx| {
        let panel = view.tree().read(cx).search_panel().read(cx);
        panel.report().unwrap().matches.len()
    });
    assert_eq!(hits, 2);
    // The second hit is the call, in the second file.
    ui.click("search-hit-1");
    assert_eq!(tabs(&mut ui), [["src/main.rs"]]);
    let at = ui.read(|view, cx| {
        let pane = view.area().read(cx).active_file().unwrap();
        let editor = pane.read(cx).editor().read(cx);
        editor.selection(cx).head
    });
    assert_eq!((at.line, at.column), (1, 4));
}

#[gpui::test]
fn a_failed_search_is_not_an_empty_one(cx: &mut TestAppContext) {
    let host = host();
    host.fail("search_content", Some("bad pattern"));
    let mut ui = page(&host, cx);
    ui.keys("secondary-shift-f");
    ui.type_text("two");
    ui.keys("enter");
    assert!(ui.has("search-retry"));
    assert!(!ui.has("search-summary"));
}

#[gpui::test]
fn a_search_that_was_replaced_is_stopped_and_its_answer_dropped(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    ui.update(|view, _, cx| {
        let panel = view.tree().read(cx).search_panel().clone();
        panel.update(cx, |it, cx| {
            it.set_pattern("alpha", cx);
            it.run(cx);
            it.set_pattern("theme", cx);
            it.run(cx);
        });
    });
    let found = ui.read(|view, cx| {
        let panel = view.tree().read(cx).search_panel().read(cx);
        panel.report().unwrap().matches[0].path.clone()
    });
    assert_eq!(found, "settings.json");
    assert!(host.take_calls().iter().any(|it| it.starts_with("cancel ")));
}

#[gpui::test]
fn find_and_replace_edit_the_draft_only(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    ui.click("code-editor");
    ui.keys("secondary-f");
    ui.type_text("t");
    ui.click("code-find-with");
    ui.type_text("T");
    ui.click("code-find-replace-all");
    let text = ui.read(|view, cx| {
        let document = view.area().read(cx).document("notes.txt").unwrap();
        document.read(cx).buffer().unwrap().text()
    });
    assert_eq!(text, "one\nTwo\nThree\n");
    assert_eq!(host.file(ROOT, "notes.txt").unwrap(), "one\ntwo\nthree\n");
}

#[gpui::test]
fn each_kind_of_file_has_its_preview(cx: &mut TestAppContext) {
    let host = host();
    host.write(ROOT, "blob.bin", vec![0u8, 1, 2, 3, 255]);
    let mut ui = page(&host, cx);
    show(&mut ui, "README.md");
    assert!(ui.has("note"));
    show(&mut ui, "data.csv");
    assert!(ui.has("preview-mode-preview"));
    assert!(!ui.has("code-editor"));
    ui.click("preview-mode-source");
    assert!(ui.has("code-editor"));
    show(&mut ui, "settings.json");
    assert!(ui.has("preview-mode-source") && !ui.has("preview-mode-split"));
    show(&mut ui, "README.md");
    ui.click("preview-mode-split");
    let mode = ui.read(|view, cx| {
        let pane = view.area().read(cx).active_file().unwrap();
        pane.read(cx).mode()
    });
    assert_eq!(mode, PreviewMode::Split);
    show(&mut ui, "blob.bin");
    assert!(ui.has("asset"));
}

#[gpui::test]
fn blame_opens_from_the_path_strip_and_a_failure_is_told(cx: &mut TestAppContext) {
    let host = host();
    let line = |line_no, content: &str| BlameLine {
        line_no,
        commit_id: "a".repeat(40),
        author_name: "Ada".into(),
        timestamp: 1_700_000_000,
        content: content.into(),
        ..Default::default()
    };
    let lines = vec![line(1, "one"), line(2, "two"), line(3, "three")];
    host.set_blame("notes.txt", None, lines);
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    ui.click("path-blame");
    assert!(ui.has("blame-line-1"));
    ui.click("path-blame");
    assert!(!ui.has("blame"));
    show(&mut ui, "data.csv");
    ui.click("path-blame");
    assert!(ui.has("blame-retry"));
}

#[gpui::test]
fn a_changed_file_is_staged_from_the_live_pulse(cx: &mut TestAppContext) {
    let host = host();
    host.set_statuses(vec![status("notes.txt", " M"), status("new.txt", "??")]);
    let mut ui = page(&host, cx);
    if !ui.has("pulse") {
        ui.click("toggle-pulse");
    }
    host.take_calls();
    ui.click("pulse-stage-notes.txt");
    assert!(has_call(&host.take_calls(), "change_index stage notes.txt"));
    assert!(ui.has("pulse-unstage-notes.txt"));
    ui.click("pulse-commit");
    let commit = Destination::View {
        view: "changes",
        section: Some("commit"),
    };
    assert_eq!(ui.last_event(), Some(SurfaceEvent::Go(commit)));
}

#[gpui::test]
fn a_status_that_cannot_be_read_is_not_a_clean_tree(cx: &mut TestAppContext) {
    let host = host();
    host.fail("status", Some("index.lock exists"));
    let mut ui = page(&host, cx);
    if !ui.has("pulse") {
        ui.click("toggle-pulse");
    }
    assert!(ui.has("pulse-failed"));
    assert!(!ui.has("pulse-clean"));
    host.fail("status", None);
    ui.click("pulse-retry");
    assert!(ui.has("pulse-clean"));
}

#[gpui::test]
fn discarding_all_asks_and_can_be_undone(cx: &mut TestAppContext) {
    let host = host();
    host.set_statuses(vec![status("notes.txt", " M")]);
    let mut ui = page(&host, cx);
    ui.click("files-discard");
    assert!(ui.has("dialog"));
    ui.click("dialog-cancel");
    assert!(!host
        .take_calls()
        .iter()
        .any(|it| it.starts_with("discard_")));
    ui.click("files-discard");
    ui.click("dialog-confirm");
    assert!(has_call(&host.take_calls(), "discard_shown notes.txt"));
    ui.click("files-undo-run");
    assert!(has_call(&host.take_calls(), "pop_stash stash-0"));
}

#[gpui::test]
fn lines_go_to_the_only_agent(cx: &mut TestAppContext) {
    let host = host();
    let explorer = host.in_memory_explorer(ROOT);
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    ui.click("code-editor");
    ui.keys("secondary-l");
    assert!(toasts(&ui).iter().any(|it| it.contains("open one first")));
    explorer.add_agent("a1", "Codex");
    ui.keys("secondary-home shift-down secondary-l");
    let sent = explorer.sent();
    assert_eq!(sent.len(), 1);
    assert_eq!(sent[0].0, "a1");
    assert!(sent[0].1.starts_with("@notes.txt#L1"));
}

#[gpui::test]
fn with_two_agents_the_person_chooses(cx: &mut TestAppContext) {
    let host = host();
    let explorer = host.in_memory_explorer(ROOT);
    explorer.add_agent("a1", "Codex");
    explorer.add_agent("a2", "Claude");
    explorer.set_change(
        "notes.txt",
        FileChange {
            unstaged: PatchText {
                text: "@@ -1 +1 @@\n-one\n+uno\n".into(),
                truncated: None,
            },
            ..Default::default()
        },
    );
    host.set_statuses(vec![status("notes.txt", " M")]);
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    ui.click("path-changes");
    ui.click("changes-send");
    assert!(explorer.sent().is_empty());
    ui.click("menu-row-1");
    let sent = explorer.sent();
    assert_eq!(sent[0].0, "a2");
    assert!(sent[0].1.contains("+uno"));
}

#[gpui::test]
fn lines_go_to_the_tray_once(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    ui.click("code-editor");
    ui.keys("secondary-home shift-down alt-secondary-l alt-secondary-l");
    assert_eq!(host.tray().len(), 1);
    assert!(toasts(&ui).iter().any(|it| it.contains("already")));
}

#[gpui::test]
fn another_folder_is_read_only_until_the_host_allows_it(cx: &mut TestAppContext) {
    let host = host();
    host.add_root("/elsewhere/notes", [("todo.txt", "milk\n")]);
    host.in_memory_explorer("/elsewhere/notes")
        .refuse_saves("The folder is read-only.");
    let mut ui = page(&host, cx);
    ui.click("files-filter");
    ui.type_text("/elsewhere/notes");
    // Pressed before the host was asked; it opens when the answer comes.
    ui.click("path-open");
    ui.cx.executor().advance_clock(Duration::from_secs(1));
    ui.settle();
    assert!(ui.has("browse-banner"));
    ui.click("tree-todo.txt");
    host.refuse_folder_edits();
    ui.click("browse-allow");
    assert!(has_call(
        &host.take_calls(),
        "allow_folder_edits /elsewhere/notes"
    ));
    assert!(ui.has("browse-allow"));
    host.fail("allow_folder_edits", Some("no window to ask in"));
    ui.click("browse-allow");
    assert!(ui.has("browse-problem"));
    ui.click("browse-back");
    assert!(ui.read(|view, _| view.browsed().is_none()));
    assert!(ui.has("tree-notes.txt"));
}

#[gpui::test]
fn a_folder_with_a_draft_is_not_left(cx: &mut TestAppContext) {
    let host = host();
    host.add_root("/elsewhere/notes", [("todo.txt", "milk\n")]);
    let mut ui = page(&host, cx);
    ui.click("files-filter");
    ui.type_text("/elsewhere/notes");
    // Pressed before the host was asked; it opens when the answer comes.
    ui.click("path-open");
    ui.cx.executor().advance_clock(Duration::from_secs(1));
    ui.settle();
    ui.click("tree-todo.txt");
    draft(&mut ui, "oat ");
    ui.click("browse-back");
    assert!(ui.read(|view, _| view.browsed().is_some()));
    show(&mut ui, "notes.txt");
    assert!(ui.read(|view, _| view.browsed().is_some()));
    assert!(toasts(&ui).iter().any(|it| it.contains("todo.txt")));
}

#[gpui::test]
fn the_page_works_from_the_keyboard(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    ui.keys("secondary-b");
    assert!(!ui.has("files-tree"));
    ui.keys("secondary-shift-e");
    assert!(ui.has("files-tree"));
    ui.keys("home down enter");
    let tabs = tabs(&mut ui);
    assert_eq!(tabs[0].len(), 1, "{tabs:?}");
    ui.click("code-margin");
    ui.keys("escape");
    assert!(!ui.has("menu"));
}

#[gpui::test]
fn what_is_above_a_file_leads_to_the_tree(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    show(&mut ui, "src/main.rs");
    ui.click("crumb-src");
    assert!(ui.has("tree-src"));
    assert!(ui.has("tree-src/main.rs"));
    ui.click("path-diff");
    let to = Destination::Diff {
        repo: PathBuf::from(ROOT),
        commit: None,
        path: Some("src/main.rs".into()),
        staged: false,
    };
    assert_eq!(ui.last_event(), Some(SurfaceEvent::Go(to)));
}

#[gpui::test]
fn the_history_of_a_file_opens_and_its_failure_is_told(cx: &mut TestAppContext) {
    let host = host();
    let explorer = host.in_memory_explorer(ROOT);
    explorer.commit(
        &"b".repeat(40),
        1_700_000_000,
        &[("notes.txt", Some("one\n"))],
    );
    let mut ui = page(&host, cx);
    ui.click("toggle-pulse");
    show(&mut ui, "notes.txt");
    assert!(ui.has("pulse-commit-bbbbbbb"));
    explorer.fail_history(Some("object missing"));
    ui.click("pulse-refresh");
    assert!(ui.has("pulse-history-failed"));
}

/// A zip with `b.txt` and `a/c.txt`, stored.
const ZIP: [u8; 211] = [
    80, 75, 3, 4, 20, 0, 0, 0, 0, 0, 0, 0, 33, 0, 134, 166, 16, 54, 5, 0, 0, 0, 5, 0, 0, 0, 5, 0,
    0, 0, 98, 46, 116, 120, 116, 104, 101, 108, 108, 111, 80, 75, 3, 4, 20, 0, 0, 0, 0, 0, 0, 0,
    33, 0, 236, 118, 163, 227, 8, 0, 0, 0, 8, 0, 0, 0, 7, 0, 0, 0, 97, 47, 99, 46, 116, 120, 116,
    104, 105, 32, 116, 104, 101, 114, 101, 80, 75, 1, 2, 20, 3, 20, 0, 0, 0, 0, 0, 0, 0, 33, 0,
    134, 166, 16, 54, 5, 0, 0, 0, 5, 0, 0, 0, 5, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 1, 0, 0, 0,
    0, 98, 46, 116, 120, 116, 80, 75, 1, 2, 20, 3, 20, 0, 0, 0, 0, 0, 0, 0, 33, 0, 236, 118, 163,
    227, 8, 0, 0, 0, 8, 0, 0, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 128, 1, 40, 0, 0, 0, 97, 47,
    99, 46, 116, 120, 116, 80, 75, 5, 6, 0, 0, 0, 0, 2, 0, 2, 0, 104, 0, 0, 0, 85, 0, 0, 0, 0, 0,
];

/// Two pixels by two.
const PNG: [u8; 74] = [
    137, 80, 78, 71, 13, 10, 26, 10, 0, 0, 0, 13, 73, 72, 68, 82, 0, 0, 0, 2, 0, 0, 0, 2, 8, 2, 0,
    0, 0, 253, 212, 154, 115, 0, 0, 0, 17, 73, 68, 65, 84, 120, 156, 99, 248, 207, 192, 0, 68, 12,
    96, 242, 63, 0, 27, 242, 3, 253, 243, 231, 75, 177, 0, 0, 0, 0, 73, 69, 78, 68, 174, 66, 96,
    130,
];

/// Room for the tree, two groups and the pulse.
fn widen(ui: &mut Page) {
    ui.cx
        .simulate_resize(gpui::size(gpui::px(1900.), gpui::px(900.)));
    ui.settle();
}

#[gpui::test]
fn allowing_edits_lets_a_folder_be_saved(cx: &mut TestAppContext) {
    let host = host();
    host.add_root("/elsewhere/notes", [("todo.txt", "milk\n")]);
    host.in_memory_explorer("/elsewhere/notes")
        .refuse_saves("The folder is read-only.");
    let mut ui = page(&host, cx);
    ui.click("files-filter");
    ui.type_text("/elsewhere/notes");
    ui.keys("enter");
    ui.cx.executor().advance_clock(Duration::from_secs(1));
    ui.settle();
    ui.click("tree-todo.txt");
    ui.click("browse-allow");
    assert!(!ui.has("browse-allow"));
    assert_eq!(tabs(&mut ui), [["todo.txt"]]);
}

#[gpui::test]
fn an_archive_lists_what_is_in_it(cx: &mut TestAppContext) {
    let host = host();
    host.write(ROOT, "pack.zip", ZIP);
    let mut ui = page(&host, cx);
    show(&mut ui, "pack.zip");
    assert!(ui.has("archive") && ui.has("archive-entry-1"));
    ui.click("archive-sort-size");
    ui.click("archive-filter");
    ui.type_text("b.txt");
    assert!(!ui.has("archive-entry-1"));
    ui.click("preview-mode-bytes");
    assert!(ui.has("hex-grid"));
}

#[gpui::test]
fn a_notebook_and_a_drawing_are_drawn(cx: &mut TestAppContext) {
    let host = host();
    let book = serde_json::json!({
        "nbformat": 4, "nbformat_minor": 5, "metadata": {"language_info": {"name": "python"}},
        "cells": [
            {"cell_type": "markdown", "metadata": {}, "source": ["# Title\n", "words"]},
            {"cell_type": "code", "metadata": {}, "execution_count": 1, "source": "1/0",
             "outputs": [
                {"output_type": "stream", "name": "stdout", "text": "hi\n"},
                {"output_type": "error", "ename": "ZeroDivisionError", "evalue": "by zero",
                 "traceback": ["line 1"]},
            ]},
        ],
    });
    host.write(ROOT, "book.ipynb", book.to_string());
    host.write(
        ROOT,
        "logo.svg",
        r##"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 10 10" onload="x()"><image href="https://example.com/a.png" width="1" height="1"/><rect width="5" height="5" fill="#f00"/></svg>"##,
    );
    host.write(ROOT, "dot.png", PNG);
    let mut ui = page(&host, cx);
    show(&mut ui, "book.ipynb");
    assert!(ui.has("notebook") && ui.has("notebook-cell-1"));
    show(&mut ui, "logo.svg");
    assert!(ui.has("svg") && ui.has("svg-stripped"));
    for it in [
        "svg-zoom-in",
        "svg-bounds",
        "svg-canvas-dark",
        "svg-details",
        "svg-copy",
    ] {
        ui.click(it);
    }
    let copied = ui.cx.read_from_clipboard().and_then(|it| it.text());
    assert!(copied.unwrap().contains("<rect"));
    show(&mut ui, "dot.png");
    assert!(ui.has("picture"));
    ui.click("picture-larger");
    ui.click("picture-actual");
}

#[gpui::test]
fn a_table_sorts_and_json_folds(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    show(&mut ui, "data.csv");
    ui.click("table-column-1");
    assert!(ui.has("table-cell-0-0"));
    ui.click("table-header");
    show(&mut ui, "settings.json");
    ui.click("preview-mode-preview");
    assert!(ui.has("json-1"));
    ui.click("json-0");
    host.write(ROOT, "bad.json", "{\"a\": }");
    show(&mut ui, "bad.json");
    assert!(ui.has("json-problem-0"));
}

#[gpui::test]
fn a_page_shows_its_outline_and_who_links_to_it(cx: &mut TestAppContext) {
    let host = host();
    host.write(ROOT, "docs/more.md", "# More\n\n## Parts\n\ntext\n");
    let link = waylode_gpui_files::wire::Backlink {
        path: "docs/more.md".into(),
        title: "More".into(),
        context: "see README".into(),
        line: 3,
        offset: 0,
    };
    host.set_backlinks("README.md", vec![link]);
    let mut ui = page(&host, cx);
    widen(&mut ui);
    show(&mut ui, "README.md");
    assert!(ui.has("note-backlinks"));
    if !ui.has("note-outline") {
        ui.click("note-outline-toggle");
    }
    ui.click("note-heading-0");
    ui.click("note-open-find");
    ui.type_text("Hello");
    ui.click("note-copy");
    ui.click("note-backlink-0");
    assert_eq!(tabs(&mut ui), [["docs/more.md"]]);
}

#[gpui::test]
fn every_part_of_the_code_bar_draws(cx: &mut TestAppContext) {
    let host = host();
    host.set_symbols(
        "src/main.rs",
        waylode_gpui_files::wire::FileSymbols {
            available: true,
            head_matches: true,
            total: 1,
            shown: 1,
            items: vec![waylode_gpui_files::wire::FileSymbol {
                symbol_name: "main".into(),
                qualified_name: "main".into(),
                kind: "function".into(),
                span_start_line: 1,
                span_end_line: 3,
            }],
            ..Default::default()
        },
    );
    let explorer = host.in_memory_explorer(ROOT);
    explorer.add_agent("a1", "Codex");
    let text = "fn main() {\n    two();\n}\n";
    explorer.commit(
        &"c".repeat(40),
        1_700_000_000,
        &[("src/main.rs", Some(text))],
    );
    explorer.commit(
        &"d".repeat(40),
        1_700_000_100,
        &[("src/main.rs", Some("fn main() {}\n"))],
    );
    let mut ui = page(&host, cx);
    widen(&mut ui);
    show(&mut ui, "src/main.rs");
    ui.click("code-outline-toggle");
    ui.click("outline-0");
    ui.click("outline-close");
    ui.click("code-copy");
    ui.click("code-margin");
    assert!(ui.has("menu"));
    ui.keys("escape");
    ui.click("path-history");
    assert!(ui.has("file-history"));
    ui.keys("alt-left");
    ui.click("path-history");
    ui.click("code-editor");
    ui.keys("secondary-a");
    ui.click("code-ask-edit");
    assert_eq!(explorer.sent().len(), 1);
    ui.click("path-editor");
    ui.click("path-default-app");
    let calls = host.take_calls();
    assert!(has_call(&calls, "open_in_editor src/main.rs"));
    assert!(has_call(&calls, "open_in_default_app src/main.rs"));
}

#[gpui::test]
fn blame_marks_authors_and_goes_to_the_commit(cx: &mut TestAppContext) {
    let host = host();
    let line = |line_no: usize, who: &str| BlameLine {
        line_no,
        commit_id: who[..1].to_lowercase().repeat(40),
        author_name: who.into(),
        author_email: format!("{who}@example.com"),
        timestamp: 1_600_000_000 + line_no as i64 * 30_000_000,
        content: format!("line {line_no}"),
        previous_commit: Some("e".repeat(40)),
        previous_path: Some("notes.txt".into()),
    };
    host.set_blame(
        "notes.txt",
        None,
        vec![line(1, "Ada"), line(2, "Bob"), line(3, "Ada")],
    );
    host.set_blame("notes.txt", Some(&"e".repeat(40)), vec![line(1, "Ada")]);
    let mut ui = page(&host, cx);
    widen(&mut ui);
    show(&mut ui, "notes.txt");
    ui.click("path-blame");
    ui.click("blame-hash-2");
    let commit = Destination::Commit {
        repo: PathBuf::from(ROOT),
        oid: "b".repeat(40),
    };
    assert_eq!(ui.last_event(), Some(SurfaceEvent::Go(commit)));
    if ui.has("blame-parent-1") {
        ui.click("blame-parent-1");
        assert!(ui.has("blame-revision"));
        ui.click("blame-back");
    }
    ui.click("blame-open-find");
    ui.type_text("line 2");
    assert!(ui.has("blame-line-2"));
}

#[gpui::test]
fn the_tree_shows_status_agents_and_several_files(cx: &mut TestAppContext) {
    let host = host();
    host.set_statuses(vec![
        status("notes.txt", " M"),
        status("data.csv", "M "),
        status("new.txt", "??"),
        status("src/main.rs", "UU"),
    ]);
    host.write(ROOT, "new.txt", "new\n");
    let mut ui = page(&host, cx);
    widen(&mut ui);
    ui.update(|view, _, cx| {
        let now = waylode_gpui_views::kit::format::now_seconds();
        view.note_agent_edit("notes.txt", "Codex", now, cx);
    });
    assert!(ui.has("agent-edit-marker"));
    assert!(ui.has("pulse-churn"));
    ui.click("tree-data.csv");
    ui.click("files-filter");
    ui.type_text("*.txt");
    ui.cx.executor().advance_clock(Duration::from_secs(1));
    ui.settle();
    assert!(ui.has("tree-notes.txt") && !ui.has("tree-data.csv"));
    ui.click("files-clear");
    assert!(ui.has("tree-data.csv"));
    ui.right_click("tree-notes.txt");
    assert!(ui.has("menu"));
    ui.keys("escape");
    ui.click("pulse-delete-new");
    ui.click("dialog-confirm");
    assert!(has_call(&host.take_calls(), "discard_shown new.txt"));
}

#[gpui::test]
fn panes_are_sized_from_the_keyboard_and_remembered(cx: &mut TestAppContext) {
    let host = host();
    let prefs = MemoryPrefs::shared();
    let mut ui = page_with(&host, prefs.clone(), cx);
    widen(&mut ui);
    show(&mut ui, "notes.txt");
    let before = ui.cx.debug_bounds("tree-edge").unwrap().left();
    ui.click("tree-edge");
    ui.keys("right right");
    let after = ui.cx.debug_bounds("tree-edge").unwrap().left();
    assert_eq!(after - before, gpui::px(32.));
    let kept: Option<serde_json::Value> = prefs.get("gitpulse_file_tree_column");
    assert_eq!(kept.unwrap()["width"], 320.);

    ui.keys("secondary-\\");
    let before = ui.cx.debug_bounds("group-divider-0").unwrap().left();
    ui.click("group-divider-0");
    ui.keys("right");
    let after = ui.cx.debug_bounds("group-divider-0").unwrap().left();
    assert!(
        (after - before - gpui::px(24.)).abs() < gpui::px(1.),
        "{before} {after}"
    );
}

#[gpui::test]
fn a_file_that_cannot_be_read_offers_another_try(cx: &mut TestAppContext) {
    let host = host();
    host.fail("read", Some("permission denied"));
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    assert!(ui.has("file-failed"));
    host.fail("read", None);
    ui.click("file-retry");
    assert!(ui.has("code-editor"));
}

#[gpui::test]
fn a_draft_of_a_deleted_file_is_saved_elsewhere(cx: &mut TestAppContext) {
    let host = host();
    let mut ui = page(&host, cx);
    show(&mut ui, "notes.txt");
    draft(&mut ui, "mine ");
    ui.update(|view, window, cx| {
        let actions = view.actions().clone();
        actions.update(cx, |it, cx| it.ask_delete("notes.txt", false, window, cx));
    });
    ui.click("dialog-confirm");
    assert!(ui.has("editor-gone"));
    ui.click("gone-save-as");
    // A name that is taken is refused, and the question stays open.
    ui.keys("secondary-a");
    ui.type_text("data.csv");
    ui.keys("enter");
    assert!(ui.has("dialog-problem"));
    ui.keys("secondary-a");
    ui.type_text("rescued.txt");
    ui.keys("enter");
    assert!(!ui.has("dialog"));
    assert!(host
        .file(ROOT, "rescued.txt")
        .unwrap()
        .starts_with("mine one"));
    assert_eq!(tabs(&mut ui), [["rescued.txt"]]);
}

#[gpui::test]
fn an_old_version_is_compared_and_brought_back(cx: &mut TestAppContext) {
    let host = host();
    let explorer = host.in_memory_explorer(ROOT);
    let (old, new) = ("a".repeat(40), "b".repeat(40));
    explorer.commit(&old, 1_700_000_000, &[("notes.txt", Some("one\n"))]);
    explorer.commit(
        &new,
        1_700_000_100,
        &[("notes.txt", Some("one\ntwo\nthree\n"))],
    );
    host.set_commit_diff(&new, "notes.txt", "@@ -1 +1,3 @@\n one\n+two\n+three\n");
    host.set_remotes(vec![waylode_gpui_files::wire::Remote {
        name: "origin".into(),
        fetch_url: Some("git@github.com:o/r.git".into()),
        is_default: true,
    }]);
    let mut ui = page(&host, cx);
    widen(&mut ui);
    show(&mut ui, "notes.txt");
    ui.click("path-history");
    ui.keys("alt-shift-[");
    assert!(ui.has("old-version"));
    ui.click("version-changes");
    assert!(ui.has("version-diff"));
    ui.click("version-compare");
    assert!(ui.has("version-same"), "the newest version is the file");

    host.fail("commit_file_diff", Some("object missing"));
    ui.click("version-changes");
    assert!(ui.has("version-diff-failed"));
    host.fail("commit_file_diff", None);
    ui.click("version-diff-retry");
    assert!(!ui.has("version-diff-failed"));

    ui.keys("alt-shift-[");
    ui.click("version-compare");
    assert!(ui.has("version-diff") && !ui.has("version-same"));
    ui.click("version-web");
    let page = format!("https://github.com/o/r/blob/{old}/notes.txt");
    assert_eq!(ui.last_event(), Some(SurfaceEvent::OpenUrl(page)));
    ui.click("version-copy-id");
    let copied = ui.cx.read_from_clipboard().and_then(|it| it.text());
    assert_eq!(copied, Some(old));

    // Git has no copy of what is there, so it is asked about first.
    host.set_statuses(vec![status("notes.txt", " M")]);
    ui.click("version-restore");
    assert!(ui.has("dialog"));
    ui.click("dialog-cancel");
    assert_eq!(host.file(ROOT, "notes.txt").unwrap(), "one\ntwo\nthree\n");
    ui.click("version-restore");
    ui.click("dialog-confirm");
    assert_eq!(host.file(ROOT, "notes.txt").unwrap(), "one\n");
}
