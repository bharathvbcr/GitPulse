// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The view driven through its real input paths in a headless window.

mod beside;

use std::sync::Arc;

use gpui::{
    point, px, ClipboardItem, Entity, EntityInputHandler, Focusable, Modifiers, MouseButton,
    MouseDownEvent, MouseUpEvent, Pixels, Point, ScrollDelta, ScrollEvent, SharedString,
    TestAppContext, VisualTestContext,
};
use waylode_explorer::groups::{GroupId, TabKind};
use waylode_explorer::tree::FileStatus;

use super::backend::{FileChange, FileContent, PatchText};
use super::document::{Body, Document, Loaded, HIGHLIGHT_DELAY};
use super::editor::CodeEditor;
use super::theme::TokenKind;
use super::{bind_keys, ExplorerView, InMemoryExplorerBackend};

/// Drives one explorer over an in-memory project.
struct Harness<'a> {
    view: Entity<ExplorerView>,
    cx: &'a mut VisualTestContext,
}

fn project() -> InMemoryExplorerBackend {
    InMemoryExplorerBackend::new([
        ("README.md", "# Hello\n"),
        ("src/lib.rs", "pub mod a;\nfn main() {}\n"),
        ("src/nested/deep.rs", "let x = 1;\n"),
        ("src/zeta.rs", "// z\n"),
    ])
}

fn open<'a>(backend: &InMemoryExplorerBackend, cx: &'a mut TestAppContext) -> Harness<'a> {
    cx.update(bind_keys);
    let backend = Arc::new(backend.clone());
    let (view, cx) = cx.add_window_view(|window, cx| {
        let view = ExplorerView::new(backend, window, cx);
        window.focus(&view.focus_handle(cx), cx);
        view
    });
    cx.run_until_parked();
    Harness { view, cx }
}

impl Harness<'_> {
    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
    }

    fn type_text(&mut self, text: &str) {
        self.cx.simulate_input(text);
    }

    fn rows(&mut self) -> Vec<String> {
        self.view.read_with(self.cx, |view, _| {
            view.tree()
                .visible_rows()
                .into_iter()
                .map(|row| row.path)
                .collect()
        })
    }

    fn selected(&mut self) -> Option<String> {
        self.view
            .read_with(self.cx, |view, _| view.tree().selected())
    }

    /// Opens a file pinned with the keyboard in it.
    fn edit(&mut self, path: &str) {
        let path = path.to_string();
        self.view.update_in(self.cx, |view, window, cx| {
            view.open_file(&path, true, true, window, cx);
        });
        self.cx.run_until_parked();
    }

    fn document(&mut self, path: &str) -> Entity<Document> {
        let document = self
            .view
            .read_with(self.cx, |view, _| view.document(path).cloned());
        document.unwrap_or_else(|| panic!("{path} is not open"))
    }

    fn text(&mut self, path: &str) -> String {
        let document = self.document(path);
        document.read_with(self.cx, |document, _| {
            document.buffer().map(|b| b.text()).unwrap_or_default()
        })
    }

    fn is_dirty(&mut self, path: &str) -> bool {
        let document = self.document(path);
        document.read_with(self.cx, |document, _| document.is_dirty())
    }

    /// `(kind, path, preview)` of every tab, per group.
    fn tabs(&mut self) -> Vec<Vec<(TabKind, String, bool)>> {
        self.view.read_with(self.cx, |view, _| {
            view.groups()
                .groups()
                .iter()
                .map(|group| {
                    group
                        .tabs()
                        .iter()
                        .map(|tab| (tab.key.kind, tab.key.path.clone(), tab.preview))
                        .collect()
                })
                .collect()
        })
    }

    fn group(&mut self, at: usize) -> GroupId {
        self.view
            .read_with(self.cx, |view, _| view.groups().groups()[at].id())
    }

    fn editor(&mut self, group: usize, path: &str) -> Entity<CodeEditor> {
        let group = self.group(group);
        let editor = self
            .view
            .read_with(self.cx, |view, _| view.editor(group, path).cloned());
        editor.unwrap_or_else(|| panic!("{path} has no editor"))
    }

    fn head(&mut self, group: usize, path: &str) -> (usize, usize) {
        let editor = self.editor(group, path);
        let head = editor.read_with(self.cx, |editor, cx| editor.selection(cx).head);
        (head.line, head.column)
    }

    fn shows(&mut self, selector: &'static str) -> bool {
        self.cx.debug_bounds(selector).is_some()
    }

    fn center(&mut self, selector: &'static str) -> Point<Pixels> {
        self.cx
            .debug_bounds(selector)
            .unwrap_or_else(|| panic!("'{selector}' is not drawn"))
            .center()
    }

    fn click(&mut self, selector: &'static str) {
        let at = self.center(selector);
        self.cx.simulate_click(at, Modifiers::default());
    }

    fn double_click(&mut self, at: Point<Pixels>) {
        for click_count in [1, 2] {
            self.cx.simulate_event(MouseDownEvent {
                position: at,
                button: MouseButton::Left,
                click_count,
                ..Default::default()
            });
            self.cx.simulate_event(MouseUpEvent {
                position: at,
                button: MouseButton::Left,
                click_count,
                ..Default::default()
            });
        }
    }

    fn drag(&mut self, from: Point<Pixels>, to: Point<Pixels>) {
        let none = Modifiers::default();
        self.cx.simulate_mouse_down(from, MouseButton::Left, none);
        // The first move starts the drag, the second reports a position.
        self.cx
            .simulate_mouse_move(from + point(px(8.), Pixels::ZERO), MouseButton::Left, none);
        self.cx.simulate_mouse_move(to, MouseButton::Left, none);
        self.cx.simulate_mouse_up(to, MouseButton::Left, none);
    }

    fn notice(&mut self) -> Option<String> {
        self.view
            .read_with(self.cx, |view, _| view.notice().map(str::to_string))
    }

    /// The accessibility tree of the last frame, as text.
    fn a11y(&mut self) -> String {
        self.cx.simulate_accessibility_activation();
        self.view.update(self.cx, |_, cx| cx.notify());
        self.cx.run_until_parked();
        self.cx
            .update(|window, _| window.debug_a11y_tree_json())
            .expect("accessibility tree")
    }
}

// Tree

#[gpui::test]
fn the_keyboard_walks_folds_and_opens(cx: &mut TestAppContext) {
    let mut ui = open(&project(), cx);
    assert_eq!(ui.rows(), ["src", "README.md"]);

    ui.keys("down");
    assert_eq!(ui.selected().as_deref(), Some("src"));
    ui.keys("right");
    assert_eq!(
        ui.rows(),
        [
            "src",
            "src/nested",
            "src/lib.rs",
            "src/zeta.rs",
            "README.md"
        ]
    );
    ui.keys("right right right");
    assert_eq!(ui.selected().as_deref(), Some("src/nested/deep.rs"));
    ui.keys("left");
    assert_eq!(ui.selected().as_deref(), Some("src/nested"));
    ui.keys("left left left");
    assert_eq!(ui.rows(), ["src", "README.md"]);
    ui.keys("end");
    assert_eq!(ui.selected().as_deref(), Some("README.md"));
    ui.keys("home");
    assert_eq!(ui.selected().as_deref(), Some("src"));

    ui.view
        .update(ui.cx, |view, cx| view.set_all_folded(false, cx));
    assert_eq!(ui.rows().len(), 6);
    ui.click("explorer-collapse");
    assert_eq!(ui.rows(), ["src", "README.md"]);
    ui.click("explorer-tree");

    // Space shows the file and stays here; Enter goes to it.
    ui.keys("end space");
    assert_eq!(
        ui.tabs(),
        [[(TabKind::File, "README.md".to_string(), true)]]
    );
    ui.keys("home");
    assert_eq!(ui.selected().as_deref(), Some("src"));
    ui.keys("end enter");
    assert_eq!(
        ui.tabs(),
        [[(TabKind::File, "README.md".to_string(), false)]]
    );
    ui.type_text("x");
    assert_eq!(ui.text("README.md"), "x# Hello\n");
}

#[gpui::test]
fn a_click_previews_and_a_double_click_keeps(cx: &mut TestAppContext) {
    let mut ui = open(&project(), cx);
    ui.click("tree-row-0");
    assert_eq!(ui.rows().len(), 5);
    ui.click("tree-row-2");
    ui.click("tree-row-3");
    assert_eq!(
        ui.tabs(),
        [[(TabKind::File, "src/zeta.rs".to_string(), true)]],
        "a second look replaces the first"
    );
    let at = ui.center("tree-row-2");
    ui.double_click(at);
    assert_eq!(
        ui.tabs(),
        [[(TabKind::File, "src/lib.rs".to_string(), false)]]
    );
}

#[gpui::test]
fn only_rows_in_view_are_drawn(cx: &mut TestAppContext) {
    let files = (0..5_000).map(|at| (format!("file-{at:05}.txt"), ""));
    let mut ui = open(&InMemoryExplorerBackend::new(files), cx);
    assert_eq!(ui.rows().len(), 5_000);
    assert!(ui.shows("tree-row-0"));
    assert!(!ui.shows("tree-row-400"));
    let drawn = ui.a11y().matches("\"TreeItem\"").count();
    assert!((5..200).contains(&drawn), "{drawn} rows drawn");

    ui.keys("home end");
    assert!(ui.shows("tree-row-4999"), "the selection scrolls into view");
}

#[gpui::test]
fn a_screen_reader_gets_a_tree(cx: &mut TestAppContext) {
    let backend = project();
    backend.set_status("src/lib.rs", FileStatus::Modified);
    let mut ui = open(&backend, cx);
    ui.keys("home right");
    let tree = ui.a11y();
    for expected in [
        "\"Tree\"",
        "Files in In-memory project",
        "lib.rs, modified",
        "\"SearchInput\"",
        "\"TabList\"",
    ] {
        assert!(tree.contains(expected), "no {expected} in {tree}");
    }
}

#[gpui::test]
fn statuses_colour_files_and_mark_their_folders(cx: &mut TestAppContext) {
    let backend = project();
    backend.set_status("src/nested/deep.rs", FileStatus::Conflicted);
    let mut ui = open(&backend, cx);
    let folder = ui
        .view
        .read_with(ui.cx, |view, _| view.tree().row(0).expect("row"));
    assert_eq!(folder.changed, 1);

    // Another program changes the project; a refresh shows it.
    backend.write("new.txt", "hi");
    backend.set_status("new.txt", FileStatus::Untracked);
    ui.keys("f5");
    ui.cx.run_until_parked();
    let row = ui.view.read_with(ui.cx, |view, _| {
        let tree = view.tree();
        tree.row(tree.index_of("new.txt").expect("listed"))
    });
    assert_eq!(row.expect("row").status, Some(FileStatus::Untracked));
}

#[gpui::test]
fn the_filter_narrows_as_it_is_typed(cx: &mut TestAppContext) {
    let mut ui = open(&project(), cx);
    ui.keys("ctrl-shift-f");
    ui.type_text("deep");
    assert_eq!(ui.rows(), ["src", "src/nested", "src/nested/deep.rs"]);

    // `srlib` is in no path, but fuzzily it is `src/lib.rs`.
    ui.keys("ctrl-a");
    ui.type_text("srlib");
    assert!(ui.rows().is_empty());
    ui.click("filter-fuzzy");
    assert!(ui.rows().contains(&"src/lib.rs".to_string()));

    ui.click("explorer-filter");
    ui.keys("escape");
    assert_eq!(ui.rows(), ["src", "README.md"]);
    ui.type_text("zeta");
    ui.keys("down down enter");
    assert_eq!(ui.tabs()[0][0].1, "src/zeta.rs");
}

#[gpui::test]
fn a_failed_listing_says_why_and_can_be_retried(cx: &mut TestAppContext) {
    let backend = project();
    backend.fail_next_list("the disk went away");
    let mut ui = open(&backend, cx);
    let failure = ui
        .view
        .read_with(ui.cx, |view, _| view.failure().map(str::to_string));
    assert_eq!(failure.as_deref(), Some("the disk went away"));
    ui.click("tree-retry");
    assert_eq!(ui.rows(), ["src", "README.md"]);

    // Later failures keep the tree and say it may be old.
    backend.fail_next_list("again");
    ui.click("explorer-refresh");
    assert_eq!(ui.rows(), ["src", "README.md"]);
    let notes = ui
        .view
        .read_with(ui.cx, |view, _| view.tree_notes().to_vec());
    assert_eq!(
        notes,
        [SharedString::from("Could not refresh the file list. again")]
    );
}

#[gpui::test]
fn paths_the_tree_refuses_are_counted(cx: &mut TestAppContext) {
    let backend = InMemoryExplorerBackend::new([("../escape", ""), ("a", ""), ("a/b", "")]);
    let ui = open(&backend, cx);
    let notes = ui
        .view
        .read_with(ui.cx, |view, _| view.tree_notes().to_vec());
    assert!(notes[0].contains("1 entry left out"), "{notes:?}");
    assert_eq!(notes.len(), 2, "{notes:?}");
}

// Editing

#[gpui::test]
fn typing_pins_dirties_and_saves(cx: &mut TestAppContext) {
    let backend = project();
    let mut ui = open(&backend, cx);
    ui.keys("end space");
    assert!(ui.tabs()[0][0].2);
    ui.click("code-editor");
    ui.keys("ctrl-end");
    ui.type_text("more");
    assert!(!ui.tabs()[0][0].2, "an edited file is no longer a preview");
    assert!(ui.is_dirty("README.md"));
    let tree = ui.a11y();
    assert!(tree.contains("README.md, unsaved"));
    assert!(tree.contains("Line 2, column 5"), "{tree}");
    assert_eq!(backend.file("README.md").as_deref(), Some("# Hello\n"));

    ui.keys("ctrl-s");
    assert_eq!(backend.file("README.md").as_deref(), Some("# Hello\nmore"));
    assert!(!ui.is_dirty("README.md"));
    // Undoing past the save is a change again.
    ui.keys("ctrl-z");
    assert!(ui.is_dirty("README.md"));
}

#[gpui::test]
fn keys_reach_the_text_buffer(cx: &mut TestAppContext) {
    let backend = InMemoryExplorerBackend::new([("a.rs", "one\ntwo\n")]);
    let mut ui = open(&backend, cx);
    ui.edit("a.rs");
    ui.keys("end enter tab");
    ui.type_text("x");
    assert_eq!(ui.text("a.rs"), "one\n    x\ntwo\n");
    ui.keys("shift-tab alt-up");
    assert_eq!(ui.text("a.rs"), "x\none\ntwo\n");
    ui.keys("shift-alt-down ctrl-/");
    assert_eq!(ui.text("a.rs"), "x\n// x\none\ntwo\n");
    ui.keys("ctrl-z ctrl-z ctrl-z");
    assert_eq!(ui.text("a.rs"), "one\nx\ntwo\n");
    ui.keys("ctrl-shift-z");
    assert_eq!(ui.text("a.rs"), "x\none\ntwo\n");
    ui.keys("ctrl-a ctrl-x");
    assert_eq!(ui.text("a.rs"), "");
    let clipboard = ui.cx.read_from_clipboard().and_then(|item| item.text());
    assert_eq!(clipboard.as_deref(), Some("x\none\ntwo\n"));
    ui.cx
        .write_to_clipboard(ClipboardItem::new_string("p\r\nq".into()));
    ui.keys("ctrl-v");
    assert_eq!(ui.text("a.rs"), "p\nq");
}

#[gpui::test]
fn the_mouse_places_and_drags_the_cursor(cx: &mut TestAppContext) {
    let backend = InMemoryExplorerBackend::new([("a.txt", "\tabc def\nsecond\n")]);
    let mut ui = open(&backend, cx);
    ui.edit("a.txt");
    // The headless font is 0.6 em wide; the gutter holds three digits.
    let char_width = 13. * 0.6;
    let text_left = 13. * 0.62 * 3. + 16. + 14.;
    let origin = ui.cx.debug_bounds("code-editor").expect("editor").origin;
    let at = |column: f32, line: f32| {
        origin + point(px(text_left + char_width * column), px(20. * line + 10.))
    };
    // The tab is drawn as four columns.
    ui.cx.simulate_click(at(5.1, 0.), Modifiers::default());
    assert_eq!(ui.head(0, "a.txt"), (0, 2));
    ui.cx.simulate_click(at(2.1, 1.), Modifiers::default());
    assert_eq!(ui.head(0, "a.txt"), (1, 2));
    ui.cx.simulate_click(at(2., 30.), Modifiers::default());
    assert_eq!(ui.head(0, "a.txt"), (2, 0), "below the text is its end");

    ui.drag(at(5.1, 0.), at(3.1, 1.));
    let editor = ui.editor(0, "a.txt");
    let text = editor.read_with(ui.cx, |editor, cx| editor.selected_text(cx));
    assert_eq!(text, "bc def\nsec");
    ui.double_click(at(9.5, 0.));
    let text = editor.read_with(ui.cx, |editor, cx| editor.selected_text(cx));
    assert_eq!(text, "def");
}

#[gpui::test]
fn an_input_method_composes_in_place(cx: &mut TestAppContext) {
    let backend = InMemoryExplorerBackend::new([("a.txt", "ab\n")]);
    let mut ui = open(&backend, cx);
    ui.edit("a.txt");
    ui.keys("right");
    let editor = ui.editor(0, "a.txt");
    editor.update_in(ui.cx, |editor, window, cx| {
        editor.replace_and_mark_text_in_range(None, "に", Some(1..1), window, cx);
        editor.replace_and_mark_text_in_range(None, "日本", Some(2..2), window, cx);
        assert_eq!(editor.marked_text_range(window, cx), Some(1..3));
        // The candidate window goes under the composed text.
        let bounds = gpui::Bounds::default();
        let one = editor.bounds_for_range(1..1, bounds, window, cx);
        let two = editor.bounds_for_range(1..3, bounds, window, cx);
        assert!(two.expect("bounds").size.width > one.expect("bounds").size.width);
    });
    ui.cx.run_until_parked();
    assert_eq!(ui.text("a.txt"), "a日本b\n");
    editor.update_in(ui.cx, |editor, window, cx| {
        editor.replace_text_in_range(None, "日本", window, cx);
        assert_eq!(editor.marked_text_range(window, cx), None);
        assert_eq!(
            editor
                .selected_text_range(false, window, cx)
                .map(|s| s.range),
            Some(3..3)
        );
    });
    assert_eq!(ui.text("a.txt"), "a日本b\n");
}

#[gpui::test]
fn colours_arrive_later_and_old_ones_are_dropped(cx: &mut TestAppContext) {
    let backend = InMemoryExplorerBackend::new([("a.rs", "let a = 1;\nlet b;\n")]);
    let mut ui = open(&backend, cx);
    ui.edit("a.rs");
    let document = ui.document("a.rs");
    let colours = |ui: &mut Harness, line| {
        document.read_with(ui.cx, |document, _| document.colours(line).to_vec())
    };
    assert_eq!(
        colours(&mut ui, 0),
        [(0..3, TokenKind::Keyword), (8..9, TokenKind::Number)]
    );
    assert_eq!(backend.calls("highlight"), 1);

    // A new line moves the colours below it before the next answer.
    ui.keys("enter");
    ui.type_text("fn");
    assert_eq!(colours(&mut ui, 2), [(0..3, TokenKind::Keyword)]);
    assert_eq!(backend.calls("highlight"), 1, "typing is not coloured yet");
    ui.cx.executor().advance_clock(HIGHLIGHT_DELAY);
    ui.cx.run_until_parked();
    assert_eq!(backend.calls("highlight"), 2, "one answer for all the keys");
    assert_eq!(ui.text("a.rs"), "\nfnlet a = 1;\nlet b;\n");
    assert_eq!(colours(&mut ui, 1), [(10..11, TokenKind::Number)]);
}

#[gpui::test]
fn a_read_only_host_never_makes_a_draft(cx: &mut TestAppContext) {
    let backend = project();
    backend.refuse_saves("This host cannot write.");
    let mut ui = open(&backend, cx);
    ui.edit("README.md");
    ui.type_text("x");
    ui.keys("enter backspace ctrl-v ctrl-z");
    assert_eq!(ui.text("README.md"), "# Hello\n");
    assert!(!ui.is_dirty("README.md"));
    ui.keys("right ctrl-s");
    assert_eq!(ui.head(0, "README.md"), (0, 1), "reading still works");
    assert_eq!(
        ui.notice().as_deref(),
        Some("Not saved. This host cannot write.")
    );
    assert_eq!(backend.calls("save"), 0);
}

// Conflicts

#[gpui::test]
fn a_save_over_newer_bytes_is_refused_until_answered(cx: &mut TestAppContext) {
    let backend = project();
    let mut ui = open(&backend, cx);
    ui.edit("README.md");
    ui.type_text("mine ");
    backend.write("README.md", "theirs\n");
    ui.keys("ctrl-s");
    assert_eq!(backend.file("README.md").as_deref(), Some("theirs\n"));
    assert!(ui.is_dirty("README.md"));
    assert!(ui.shows("conflict"));
    assert!(ui.a11y().contains("changed on disk since it was opened"));

    // A plain save stays refused; overwriting is its own answer.
    ui.keys("ctrl-s");
    assert_eq!(backend.file("README.md").as_deref(), Some("theirs\n"));
    ui.click("conflict-overwrite");
    assert_eq!(backend.file("README.md").as_deref(), Some("mine # Hello\n"));
    assert!(!ui.shows("conflict"));
    assert!(!ui.is_dirty("README.md"));
}

#[gpui::test]
fn overwriting_agrees_to_one_version_only(cx: &mut TestAppContext) {
    let backend = project();
    let mut ui = open(&backend, cx);
    ui.edit("README.md");
    ui.type_text("mine ");
    backend.write("README.md", "theirs\n");
    ui.keys("ctrl-s");
    backend.write("README.md", "newer still\n");
    ui.click("conflict-overwrite");
    assert_eq!(backend.file("README.md").as_deref(), Some("newer still\n"));
    assert!(ui.shows("conflict"));
}

#[gpui::test]
fn reloading_a_conflict_takes_the_file_on_disk(cx: &mut TestAppContext) {
    let backend = project();
    let mut ui = open(&backend, cx);
    ui.edit("README.md");
    ui.type_text("mine ");
    backend.write("README.md", "theirs\n");
    ui.keys("ctrl-s");
    ui.click("conflict-reload");
    assert_eq!(ui.text("README.md"), "theirs\n");
    assert!(!ui.is_dirty("README.md"));
    assert!(!ui.shows("conflict"));
}

#[gpui::test]
fn a_refresh_updates_clean_files_and_spares_drafts(cx: &mut TestAppContext) {
    let backend = project();
    let mut ui = open(&backend, cx);
    ui.edit("src/lib.rs");
    ui.edit("README.md");
    ui.type_text("mine ");
    backend.write("README.md", "theirs\n");
    backend.write("src/lib.rs", "// new\n");
    ui.keys("f5");
    assert_eq!(ui.text("src/lib.rs"), "// new\n");
    assert_eq!(ui.text("README.md"), "mine # Hello\n");
    assert!(ui.shows("conflict"));
}

#[gpui::test]
fn typing_during_a_save_stays_unsaved(cx: &mut TestAppContext) {
    let backend = project();
    let mut ui = open(&backend, cx);
    ui.edit("README.md");
    ui.type_text("a");
    ui.view.update_in(ui.cx, |view, window, cx| {
        view.save("README.md", false, window, cx);
    });
    let editor = ui.editor(0, "README.md");
    editor.update_in(ui.cx, |editor, window, cx| {
        editor.replace_text_in_range(None, "b", window, cx);
    });
    ui.cx.run_until_parked();
    assert_eq!(backend.file("README.md").as_deref(), Some("a# Hello\n"));
    assert!(ui.is_dirty("README.md"));
    ui.keys("ctrl-s");
    assert_eq!(backend.file("README.md").as_deref(), Some("ab# Hello\n"));
}

// Tabs and groups

#[gpui::test]
fn closing_unsaved_work_asks_first(cx: &mut TestAppContext) {
    let backend = project();
    let mut ui = open(&backend, cx);
    ui.edit("README.md");
    ui.type_text("x");
    ui.click("tab-close-0");
    assert!(ui.shows("close-prompt"));
    ui.click("prompt-cancel");
    assert_eq!(ui.tabs()[0].len(), 1);
    assert_eq!(ui.text("README.md"), "x# Hello\n");

    ui.keys("ctrl-w");
    ui.click("prompt-save");
    assert!(ui.tabs()[0].is_empty());
    assert_eq!(backend.file("README.md").as_deref(), Some("x# Hello\n"));

    ui.keys("ctrl-shift-t");
    ui.type_text("y");
    ui.keys("ctrl-w");
    ui.click("prompt-discard");
    assert!(ui.tabs()[0].is_empty());
    assert_eq!(backend.file("README.md").as_deref(), Some("x# Hello\n"));
}

#[gpui::test]
fn a_refused_save_keeps_the_closing_tab(cx: &mut TestAppContext) {
    let backend = project();
    let mut ui = open(&backend, cx);
    ui.edit("README.md");
    ui.type_text("x");
    backend.refuse_saves("policy says no");
    ui.keys("ctrl-w");
    ui.click("prompt-save");
    assert_eq!(ui.text("README.md"), "x# Hello\n");
    assert!(ui.shows("save-error"));
    assert!(!ui.shows("close-prompt"));
}

#[gpui::test]
fn a_split_shares_the_draft_and_keeps_two_cursors(cx: &mut TestAppContext) {
    let backend = project();
    let mut ui = open(&backend, cx);
    ui.edit("src/lib.rs");
    ui.keys("down right right");
    ui.keys("ctrl-\\");
    assert_eq!(ui.tabs().len(), 2);
    assert_eq!(ui.head(1, "src/lib.rs"), (1, 2), "the split starts there");
    ui.keys("ctrl-home");
    ui.type_text("// ");
    assert_eq!(ui.text("src/lib.rs"), "// pub mod a;\nfn main() {}\n");
    assert_eq!(ui.head(0, "src/lib.rs"), (1, 2));
    assert_eq!(ui.head(1, "src/lib.rs"), (0, 3));
    // Typing in the first half goes to its own cursor.
    ui.keys("f6");
    ui.type_text("!");
    assert_eq!(ui.text("src/lib.rs"), "// pub mod a;\nfn! main() {}\n");
    assert_eq!(ui.head(1, "src/lib.rs"), (0, 3));

    // One half can close without a question: the draft lives in the other.
    ui.keys("ctrl-w");
    assert!(!ui.shows("close-prompt"));
    assert_eq!(ui.tabs().len(), 1);
    assert!(ui.is_dirty("src/lib.rs"));

    ui.keys("ctrl-\\ ctrl-\\ ctrl-\\");
    assert_eq!(ui.tabs().len(), 3);
    assert!(ui.notice().expect("notice").contains("At most 3 groups"));
}

#[gpui::test]
fn tabs_move_by_drag_and_key(cx: &mut TestAppContext) {
    let mut ui = open(&project(), cx);
    ui.edit("README.md");
    ui.edit("src/lib.rs");
    ui.edit("src/zeta.rs");
    let names = |ui: &mut Harness, group: usize| -> Vec<String> {
        ui.tabs()[group].iter().map(|tab| tab.1.clone()).collect()
    };
    let (from, to) = (ui.center("tab-2"), ui.center("tab-0"));
    ui.drag(from, to);
    assert_eq!(
        names(&mut ui, 0),
        ["src/zeta.rs", "README.md", "src/lib.rs"]
    );

    ui.keys("ctrl-tab");
    ui.keys("ctrl-\\");
    assert_eq!(names(&mut ui, 1), ["README.md"]);
    // The cursor moves with its tab.
    ui.keys("f6 ctrl-tab down right");
    ui.keys("shift-f6");
    assert_eq!(names(&mut ui, 0), ["src/zeta.rs", "README.md"]);
    assert_eq!(names(&mut ui, 1), ["README.md", "src/lib.rs"]);
    assert_eq!(ui.head(1, "src/lib.rs"), (1, 1));

    // Dropped behind the tabs of the other group. The selector names a tab in
    // each; the one drawn last is in the right group.
    let from = ui.center("tab-1");
    let strip = ui.cx.debug_bounds("tab-strip-0").expect("strip");
    ui.drag(from, point(strip.right() - px(10.), strip.center().y));
    assert_eq!(
        names(&mut ui, 0),
        ["src/zeta.rs", "README.md", "src/lib.rs"]
    );
    assert_eq!(ui.head(0, "src/lib.rs"), (1, 1));
}

/// Many open files, more than the strip has room for.
fn crowded(cx: &mut TestAppContext) -> Harness<'_> {
    let files: Vec<(String, &str)> = (0..40)
        .map(|at| (format!("src/quite_a_long_file_name_{at:02}.rs"), "// x\n"))
        .collect();
    let backend =
        InMemoryExplorerBackend::new(files.iter().map(|(path, text)| (path.as_str(), *text)));
    let mut ui = open(&backend, cx);
    for (path, _) in &files {
        ui.edit(path);
    }
    ui
}

/// Whether the whole of a tab is inside the strip, so it can be seen.
fn in_strip(ui: &mut Harness, tab: &'static str) -> bool {
    let strip = ui.cx.debug_bounds("tab-strip-0").expect("strip");
    let tab = ui.cx.debug_bounds(tab).expect("tab");
    tab.left() >= strip.left() - px(1.) && tab.right() <= strip.right() + px(1.)
}

#[gpui::test]
fn the_active_tab_is_brought_into_the_strip(cx: &mut TestAppContext) {
    let mut ui = crowded(cx);
    assert!(in_strip(&mut ui, "tab-39"), "the file just opened");
    assert!(!in_strip(&mut ui, "tab-0"), "the strip must overflow");

    // Past the last tab is the first, at the other end.
    ui.keys("ctrl-tab");
    assert!(in_strip(&mut ui, "tab-0"));
    ui.keys("ctrl-shift-tab");
    assert!(in_strip(&mut ui, "tab-39"));
}

#[gpui::test]
fn a_strip_scrolled_by_hand_stays_until_another_tab_is_chosen(cx: &mut TestAppContext) {
    let mut ui = crowded(cx);
    let at = ui.cx.debug_bounds("tab-strip-0").expect("strip").center();
    // A mouse wheel turns only one way; the strip takes it sideways.
    ui.cx.simulate_event(ScrollEvent {
        position: at,
        delta: ScrollDelta::Pixels(point(px(0.), px(20_000.))),
        ..Default::default()
    });
    assert!(
        in_strip(&mut ui, "tab-0"),
        "the wheel reaches the first tab"
    );

    // Drawn again for any other reason, it is left where it was put.
    ui.view.update(ui.cx, |_, cx| cx.notify());
    ui.cx.run_until_parked();
    assert!(in_strip(&mut ui, "tab-0"));

    ui.edit("src/quite_a_long_file_name_20.rs");
    assert!(in_strip(&mut ui, "tab-20"));
}

#[gpui::test]
fn dividers_resize_groups_and_the_tree(cx: &mut TestAppContext) {
    let mut ui = open(&project(), cx);
    ui.edit("README.md");
    ui.keys("ctrl-\\");
    let groups = ui.cx.debug_bounds("groups").expect("groups");
    let from = ui.center("divider-1");
    ui.drag(
        from,
        point(groups.left() + groups.size.width * 0.75, from.y),
    );
    let fraction = ui
        .view
        .read_with(ui.cx, |view, _| view.groups().groups()[0].fraction());
    assert!((fraction - 0.75).abs() < 0.02, "{fraction}");

    let from = ui.center("tree-edge");
    ui.drag(from, point(px(400.), from.y));
    let edge = ui.center("tree-edge").x;
    assert!((edge - px(402.)).abs() < px(3.), "{edge:?}");
    let from = ui.center("tree-edge");
    ui.drag(from, point(px(2.), from.y));
    assert!(ui.center("tree-edge").x > px(100.), "the tree stays usable");
}

#[gpui::test]
fn an_answer_for_a_closed_file_is_dropped(cx: &mut TestAppContext) {
    let backend = project();
    let mut ui = open(&backend, cx);
    ui.view.update_in(ui.cx, |view, window, cx| {
        view.open_file("README.md", false, false, window, cx);
        // Replaces the preview before the first read has answered.
        view.open_file("src/lib.rs", false, false, window, cx);
    });
    ui.cx.run_until_parked();
    ui.view.read_with(ui.cx, |view, _| {
        assert_eq!(view.dropped_answers(), 1);
        assert!(view.document("README.md").is_none());
    });
    assert_eq!(ui.text("src/lib.rs"), "pub mod a;\nfn main() {}\n");
}

#[gpui::test]
fn an_older_read_never_replaces_a_newer_one(cx: &mut TestAppContext) {
    let mut ui = open(&project(), cx);
    ui.edit("README.md");
    let answer = |text: &str| Loaded {
        content: Ok(FileContent::Text {
            text: text.to_string(),
            base: Some(text.to_string()),
            read_only: None,
        }),
        preview: None,
    };
    let document = ui.document("README.md");
    document.update(ui.cx, |document, cx| {
        let (first, second) = (document.begin_load(), document.begin_load());
        assert!(document.finish_load(second, answer("new"), cx));
        assert!(!document.finish_load(first, answer("old"), cx));
    });
    assert_eq!(ui.text("README.md"), "new");
}

// Changes

const PATCH: &str = "diff --git a/src/lib.rs b/src/lib.rs\n--- a/src/lib.rs\n+++ b/src/lib.rs\n@@ -1,4 +1,4 @@\n-pub mod b;\n+pub mod a;\n fn main() {}\n \n-old\n+new\n";

#[gpui::test]
fn changes_open_beside_the_file(cx: &mut TestAppContext) {
    let backend = project();
    backend.set_change(
        "src/lib.rs",
        FileChange {
            staged: PatchText {
                text: PATCH.to_string(),
                truncated: None,
            },
            unstaged: PatchText {
                text: PATCH.to_string(),
                truncated: Some("over 1 MB".to_string()),
            },
        },
    );
    let mut ui = open(&backend, cx);
    ui.edit("src/lib.rs");
    ui.keys("ctrl-shift-d");
    assert_eq!(ui.tabs()[0][1].0, TabKind::Diff);
    assert!(ui.shows("diff-pane"));
    assert!(ui.shows("diff-truncated"));
    assert!(ui.a11y().contains("4 added, 4 removed"));

    let group = ui.group(0);
    let diff = ui
        .view
        .read_with(ui.cx, |view, _| view.diff(group, "src/lib.rs").cloned())
        .expect("diff");
    let current = |ui: &mut Harness| diff.read_with(ui.cx, |diff, _| diff.current_change());
    let mut seen = Vec::new();
    for _ in 0..4 {
        ui.keys("f7");
        seen.push(current(&mut ui).expect("a change"));
    }
    let mut sorted = seen.clone();
    sorted.dedup();
    assert_eq!(sorted.len(), 4, "two changes in each patch: {seen:?}");
    ui.keys("f7");
    assert_eq!(current(&mut ui), seen.last().copied(), "stops at the end");
    ui.keys("shift-f7 shift-f7");
    assert_eq!(current(&mut ui), Some(seen[1]), "back over the boundary");

    // Saving reads the changes again.
    let asked = backend.calls("change_since_head");
    ui.edit("src/lib.rs");
    ui.type_text("x");
    ui.keys("ctrl-s");
    assert_eq!(backend.calls("change_since_head"), asked + 1);
}

#[gpui::test]
fn a_file_without_changes_says_so(cx: &mut TestAppContext) {
    let mut ui = open(&project(), cx);
    ui.keys("end ctrl-shift-d");
    assert!(ui.shows("diff-pane"));
    assert!(!ui.shows("diff-toolbar"));
}

// Previews

#[gpui::test]
fn a_table_opens_as_a_table_and_as_text(cx: &mut TestAppContext) {
    let backend = InMemoryExplorerBackend::new([("data.csv", "name,count\napples,3\npears\n")]);
    let mut ui = open(&backend, cx);
    ui.edit("data.csv");
    assert!(ui.shows("preview-pane"));
    assert!(!ui.shows("code-editor"));
    assert!(ui.shows("preview-notes"), "the short row is mentioned");
    let tree = ui.a11y();
    assert!(tree.contains("Table, 2 rows and 2 columns"), "{tree}");
    assert!(!tree.contains("Line 1"), "a table has no cursor");

    ui.click("view-switch-button");
    assert!(ui.shows("code-editor"));
    ui.click("code-editor");
    ui.type_text("x");
    assert!(ui.is_dirty("data.csv"));
    ui.keys("ctrl-shift-v");
    assert!(ui.shows("preview-pane"));
}

#[gpui::test]
fn notebooks_archives_pictures_and_binaries_open(cx: &mut TestAppContext) {
    let notebook = r#"{"cells":[{"cell_type":"code","execution_count":2,"source":["1+1\n","2"],
        "outputs":[{"output_type":"stream","name":"stdout","text":["2\n"]}]}],
        "metadata":{"language_info":{"name":"python"}},"nbformat":4,"nbformat_minor":5}"#;
    let mut tar = vec![0u8; 512];
    tar[..5].copy_from_slice(b"a.txt");
    tar[100..107].copy_from_slice(b"0000644");
    tar[124..135].copy_from_slice(b"00000000000");
    tar[156] = b'0';
    tar[257..263].copy_from_slice(b"ustar\0");
    tar[148..156].fill(b' ');
    let sum: u32 = tar.iter().map(|byte| u32::from(*byte)).sum();
    tar[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    tar.extend([0u8; 1024]);
    let backend = InMemoryExplorerBackend::new([
        ("a.ipynb", notebook.as_bytes().to_vec()),
        ("b.tar", tar),
        ("c.png", b"\x89PNG not really".to_vec()),
        ("d.bin", vec![0, 1, 2]),
        ("e.zip", b"not a zip".to_vec()),
    ]);
    let mut ui = open(&backend, cx);
    ui.edit("a.ipynb");
    assert!(ui.a11y().contains("Notebook, 1 cell, python"));
    ui.edit("b.tar");
    assert!(ui.a11y().contains("tar archive, 1 entry"));
    ui.edit("c.png");
    let picture = ui.document("c.png");
    picture.read_with(ui.cx, |document, _| {
        assert!(matches!(document.body(), Body::Image(_)));
    });
    ui.edit("d.bin");
    let binary = ui.document("d.bin");
    binary.read_with(ui.cx, |document, _| {
        assert!(matches!(document.body(), Body::Binary { size: 3, .. }));
    });
    ui.type_text("x");
    assert!(!ui.is_dirty("d.bin"));
    ui.edit("e.zip");
    assert!(ui.a11y().contains("No preview"));
    // Keys work in panes without an editor too.
    ui.keys("ctrl-w ctrl-tab ctrl-w");
    assert_eq!(ui.tabs()[0].len(), 3);
}

// Agents

#[gpui::test]
fn a_selection_goes_to_the_chosen_agent(cx: &mut TestAppContext) {
    let backend = project();
    let mut ui = open(&backend, cx);
    ui.edit("src/lib.rs");
    ui.keys("ctrl-shift-a");
    assert!(ui.notice().expect("notice").contains("Select some code"));
    assert_eq!(backend.calls("agents"), 0);
    ui.keys("escape");

    ui.keys("down shift-down ctrl-shift-a");
    assert!(ui.shows("send-to-agent"));
    assert!(!ui.shows("agent-choice"), "nobody is there to send to");
    ui.keys("escape");
    assert!(!ui.shows("send-to-agent"));

    backend.add_agent("s1", "Claude on main");
    ui.keys("ctrl-shift-a");
    assert!(backend.sent().is_empty(), "nothing goes without a choice");
    ui.click("agent-choice");
    assert_eq!(
        backend.sent(),
        [(
            "s1".to_string(),
            "src/lib.rs:2\n```\nfn main() {}\n```\n".to_string()
        )]
    );
    assert_eq!(ui.notice().as_deref(), Some("Sent to s1."));
}

#[gpui::test]
fn a_long_line_scrolls_to_its_cursor(cx: &mut TestAppContext) {
    let backend = InMemoryExplorerBackend::new([("a.txt", "x".repeat(2_000))]);
    let mut ui = open(&backend, cx);
    ui.edit("a.txt");
    ui.keys("end");
    let editor = ui.editor(0, "a.txt");
    let offset = |ui: &mut Harness| {
        editor.read_with(ui.cx, |editor, _| {
            editor.scroll_handle().0.borrow().base_handle.offset().x
        })
    };
    assert!(offset(&mut ui) < px(-1_000.));
    ui.keys("home");
    assert_eq!(offset(&mut ui), Pixels::ZERO);
}
