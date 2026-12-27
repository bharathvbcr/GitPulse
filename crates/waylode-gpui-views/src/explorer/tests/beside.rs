// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Language findings, the margin, the overview and the history of a file.

use std::time::Duration;

use gpui::{size, ScrollStrategy};
use waylode_explorer::guards::GuardReport;
use waylode_explorer::margin::ChangeKind;

use super::*;
use crate::explorer::guards::{Guards, GUARD_DELAY};
use crate::explorer::history::{FileHistory, PAGE};
use crate::explorer::margin::{Margin, PACE};
use crate::explorer::settings::MarginSide;

const GO: &str = "package main\n\nfunc main()\n{\n\tprintln(1)\n}\n";
const GO_FIXED: &str = "package main\n\nfunc main() {\n\tprintln(1)\n}\n";

impl Harness<'_> {
    fn wait(&mut self, time: Duration) {
        self.cx.executor().advance_clock(time);
        self.cx.run_until_parked();
    }

    fn guards(&mut self, path: &str) -> Entity<Guards> {
        self.view
            .read_with(self.cx, |view, _| {
                view.beside(path).and_then(|it| it.guards.clone())
            })
            .expect("guards")
    }

    fn margin(&mut self, path: &str) -> Entity<Margin> {
        self.view
            .read_with(self.cx, |view, _| {
                view.beside(path).map(|it| it.margin.clone())
            })
            .expect("margin")
    }

    fn history(&mut self, path: &str) -> Entity<FileHistory> {
        let group = self.group(0);
        self.view
            .read_with(self.cx, |view, _| view.history(group, path).cloned())
            .expect("history")
    }

    fn side(&mut self, side: MarginSide) {
        self.view.update(self.cx, |view, cx| {
            view.settings().update(cx, |settings, cx| {
                settings.side = side;
                cx.notify();
            });
        });
        self.cx.run_until_parked();
    }

    /// `(kind, first line, last line)` of each change, from zero, end excluded.
    fn changes(&mut self, path: &str) -> Option<Vec<(ChangeKind, usize, usize)>> {
        let margin = self.margin(path);
        margin.read_with(self.cx, |margin, _| {
            Some(
                margin
                    .changes()?
                    .marks
                    .iter()
                    .map(|mark| (mark.kind, mark.lines.start, mark.lines.end))
                    .collect(),
            )
        })
    }

    fn margin_notes(&mut self, path: &str) -> String {
        let margin = self.margin(path);
        margin.read_with(self.cx, |margin, _| margin.notes().join(" "))
    }

    fn said(&mut self) -> String {
        self.view.read_with(self.cx, |view, _| {
            view.announcement().unwrap_or_default().to_string()
        })
    }

    /// The text of the editor on screen.
    fn on_screen(&mut self, path: &str) -> Option<String> {
        let group = self.group(0);
        self.view.read_with(self.cx, |view, cx| {
            let editor = view.shown_editor(group, path, cx)?;
            let document = editor.read(cx).document().read(cx);
            Some(document.buffer()?.text())
        })
    }

    fn banner(&mut self, path: &str) -> String {
        let history = self.history(path);
        history.read_with(self.cx, |history, _| {
            history.banner_text().unwrap_or_default()
        })
    }
}

// Language findings

#[gpui::test]
fn a_go_brace_on_its_own_line_is_marked_and_fixed(cx: &mut TestAppContext) {
    let mut ui = open(&InMemoryExplorerBackend::new([("main.go", GO)]), cx);
    ui.edit("main.go");
    assert!(ui.a11y().contains("Checking"), "nothing is claimed yet");
    ui.wait(GUARD_DELAY);
    let tree = ui.a11y();
    assert!(!tree.contains("Checking"), "{tree}");
    let guards = ui.guards("main.go");
    let lines = guards.read_with(ui.cx, |guards, cx| {
        guards.lines(cx).into_keys().collect::<Vec<_>>()
    });
    assert_eq!(lines, [3], "the mark is on the line with the brace");

    ui.click("guards-list-toggle");
    let tree = ui.a11y();
    assert!(tree.contains("Error, line 4: "), "{tree}");
    // A finding is a way to its place.
    ui.click("finding-0");
    assert_eq!(ui.head(0, "main.go").0, 3);

    ui.click("finding-fix-0");
    assert_eq!(ui.text("main.go"), GO_FIXED);
    ui.wait(GUARD_DELAY);
    assert!(ui.a11y().contains("No layout problems found"));
    // The fix is one step, and the keyboard is back in the text.
    ui.keys("ctrl-z");
    assert_eq!(ui.text("main.go"), GO);
    assert!(!ui.is_dirty("main.go"));
}

#[gpui::test]
fn findings_wait_for_typing_to_pause_and_never_mark_other_text(cx: &mut TestAppContext) {
    let mut ui = open(&InMemoryExplorerBackend::new([("main.go", GO)]), cx);
    ui.edit("main.go");
    ui.wait(GUARD_DELAY);
    let guards = ui.guards("main.go");
    let marks = |ui: &mut Harness| guards.read_with(ui.cx, |guards, cx| guards.lines(cx).len());
    assert_eq!(marks(&mut ui), 1);
    ui.click("guards-list-toggle");

    ui.edit("main.go");
    ui.keys("ctrl-home enter");
    ui.cx.run_until_parked();
    assert_eq!(marks(&mut ui), 0, "the mark would be a line off");
    let before = ui.text("main.go");
    ui.click("finding-fix-0");
    assert_eq!(ui.text("main.go"), before, "a stale fix does nothing");

    ui.wait(GUARD_DELAY / 2);
    ui.edit("main.go");
    ui.keys("ctrl-home enter");
    ui.wait(GUARD_DELAY / 2);
    assert_eq!(marks(&mut ui), 0, "typing went on, so the wait began again");
    ui.wait(GUARD_DELAY);
    assert_eq!(marks(&mut ui), 1);
}

#[gpui::test]
fn checks_can_be_turned_off_and_on(cx: &mut TestAppContext) {
    let mut ui = open(&InMemoryExplorerBackend::new([("main.go", GO)]), cx);
    ui.edit("main.go");
    ui.wait(GUARD_DELAY);
    ui.click("guards-switch");
    ui.wait(GUARD_DELAY);
    assert!(ui.a11y().contains("Language checks are off"));
    assert!(!ui.shows("guards-list-toggle"));
    ui.click("guards-switch");
    ui.wait(GUARD_DELAY);
    assert!(ui.shows("guards-list-toggle"));
}

#[gpui::test]
fn a_check_that_breaks_or_stops_early_says_so(cx: &mut TestAppContext) {
    let long = format!(
        "package a\n// {}\n",
        "x".repeat(waylode_explorer::guards::MAX_GUARD_BYTES)
    );
    let files = [("main.go", GO.to_string()), ("long.go", long)];
    let mut ui = open(&InMemoryExplorerBackend::new(files), cx);
    ui.edit("long.go");
    ui.wait(GUARD_DELAY);
    let tree = ui.a11y();
    assert!(!tree.contains("No layout problems found"), "{tree}");

    ui.edit("main.go");
    let guards = ui.guards("main.go");
    guards.update(ui.cx, |guards, cx| {
        guards.check_with(|_, _| panic!("broken rule"), cx);
    });
    ui.wait(GUARD_DELAY);
    assert!(ui.a11y().contains("Couldn't run the language checks"));

    guards.update(ui.cx, |guards, cx| {
        guards.check_with(
            |path, text| GuardReport {
                truncated: true,
                ..waylode_explorer::guards::check(path, text)
            },
            cx,
        );
    });
    ui.wait(GUARD_DELAY);
    assert!(ui.a11y().contains("only the first are listed"));
}

#[gpui::test]
fn only_text_that_can_be_edited_is_checked(cx: &mut TestAppContext) {
    let backend = InMemoryExplorerBackend::new([("main.go", GO), ("a.rs", "fn a()\n{\n}\n")]);
    let mut ui = open(&backend, cx);
    ui.edit("a.rs");
    ui.wait(GUARD_DELAY);
    assert!(!ui.shows("language-guards"), "there are no rules for Rust");
    ui.edit("main.go");
    ui.wait(GUARD_DELAY);
    assert!(ui.shows("language-guards"));

    backend.refuse_saves("Not here.");
    ui.keys("f5");
    ui.wait(GUARD_DELAY);
    assert!(!ui.shows("language-guards"));
}

// Margin

fn committed() -> InMemoryExplorerBackend {
    let backend = InMemoryExplorerBackend::new([
        ("a.txt", "one\nTWO\nthree\nfive\nsix\n"),
        ("new.txt", "fresh\n"),
    ]);
    backend.commit("aaaaaaaa01", 100, &[("a.txt", Some("one\ntwo\nthree\n"))]);
    backend.commit(
        "bbbbbbbb02",
        200,
        &[("a.txt", Some("one\ntwo\nthree\nfour\nfive\n"))],
    );
    backend
}

#[gpui::test]
fn changes_are_marked_as_they_are_typed(cx: &mut TestAppContext) {
    use ChangeKind::{Added, Deleted, Modified};
    let mut ui = open(&committed(), cx);
    ui.edit("a.txt");
    assert_eq!(
        ui.changes("a.txt"),
        Some(vec![(Modified, 1, 2), (Deleted, 3, 3), (Added, 4, 5)])
    );
    assert!(ui.a11y().contains("Margin: changes, 3 changes"));
    ui.keys("ctrl-home");
    ui.type_text("zero");
    ui.keys("enter");
    assert_eq!(
        ui.changes("a.txt").expect("marks")[0],
        (Added, 0, 1),
        "without a wait in a short file"
    );
    ui.keys("ctrl-z ctrl-z");
    assert_eq!(ui.changes("a.txt").expect("marks")[0], (Modified, 1, 2));
}

#[gpui::test]
fn keys_step_through_changes_and_say_where_they_are(cx: &mut TestAppContext) {
    let mut ui = open(&committed(), cx);
    ui.edit("a.txt");
    ui.keys("alt-f5");
    assert_eq!(ui.head(0, "a.txt").0, 1);
    assert!(ui.said().contains("Change 1 of 3"), "{}", ui.said());
    ui.keys("alt-f5");
    assert_eq!(ui.head(0, "a.txt").0, 3);
    ui.keys("alt-shift-f5");
    assert_eq!(ui.head(0, "a.txt").0, 1);

    ui.edit("new.txt");
    ui.keys("alt-f5");
    assert!(ui.said().contains("isn't in a commit yet"), "{}", ui.said());
}

#[gpui::test]
fn the_strip_works_from_the_keyboard(cx: &mut TestAppContext) {
    let mut ui = open(&committed(), cx);
    ui.edit("a.txt");
    ui.keys("alt-shift-b down up enter");
    let editor = ui.editor(0, "a.txt");
    let card = editor.read_with(ui.cx, |editor, _| editor.card());
    assert_eq!(card.map(|card| (card.mark, card.pinned)), Some((0, true)));
    let tree = ui.a11y();
    assert!(ui.shows("margin-card"));
    assert!(tree.contains("Before: two"), "{tree}");
    // Enter in the card is for its buttons, not for the strip.
    ui.keys("tab tab enter");
    let enter = gpui::Keystroke::parse("enter").expect("a key");
    ui.cx.simulate_event(gpui::KeyUpEvent { keystroke: enter });
    assert_eq!(ui.head(0, "a.txt").0, 3);
    assert!(!ui.shows("margin-card"));
    // The card had the keyboard, which goes on to the text and not nowhere.
    ui.type_text("Q");
    assert!(ui.text("a.txt").contains('Q'), "{}", ui.text("a.txt"));
    ui.keys("backspace");

    // A press anywhere else, or Escape from anywhere, closes it.
    ui.keys("alt-shift-b enter");
    ui.click("overview");
    assert!(!ui.shows("margin-card"));
    let strip = ui.cx.debug_bounds("margin-strip").expect("strip");
    let mark = strip.origin + point(px(4.), px(30.));
    ui.cx.simulate_click(mark, Modifiers::default());
    assert!(ui.shows("margin-card"));
    ui.cx.simulate_click(mark, Modifiers::default());
    assert!(!ui.shows("margin-card"), "a second press on the mark");
    ui.cx.simulate_click(mark, Modifiers::default());
    ui.keys("ctrl-shift-e escape");
    assert!(!ui.shows("margin-card"));

    ui.edit("a.txt");
    ui.keys("alt-shift-b enter");
    assert!(ui.shows("margin-card"));
    ui.keys("escape");
    assert!(!ui.shows("margin-card"));
    ui.keys("escape");
    ui.type_text("x");
    assert!(ui.is_dirty("a.txt"), "a second Escape is back in the text");
}

#[gpui::test]
fn the_pointer_opens_a_card_without_moving_the_cursor(cx: &mut TestAppContext) {
    let mut ui = open(&committed(), cx);
    ui.edit("a.txt");
    let strip = ui.cx.debug_bounds("margin-strip").expect("strip");
    let at = strip.origin + point(px(4.), px(30.));
    ui.cx.simulate_mouse_move(at, None, Modifiers::default());
    assert!(!ui.shows("margin-card"), "not while passing over");
    ui.wait(Duration::from_millis(200));
    assert!(ui.shows("margin-card"));
    let away = strip.origin + point(px(300.), px(400.));
    ui.cx.simulate_mouse_move(away, None, Modifiers::default());
    ui.wait(Duration::from_millis(300));
    assert!(!ui.shows("margin-card"));

    ui.cx.simulate_click(at, Modifiers::default());
    assert!(ui.shows("margin-card"));
    assert_eq!(ui.head(0, "a.txt"), (0, 0));
    ui.type_text("x");
    assert!(ui.text("a.txt").starts_with('x'), "the keyboard stayed");
    assert!(!ui.shows("margin-card"), "its lines may have moved");
}

#[gpui::test]
fn blame_names_who_and_opens_what_was_there_before(cx: &mut TestAppContext) {
    let mut ui = open(&committed(), cx);
    ui.edit("a.txt");
    ui.side(MarginSide::BlameNames);
    let runs = ui.margin("a.txt").read_with(ui.cx, |margin, _| {
        let drawn = margin.blame().expect("blame");
        drawn
            .marks
            .iter()
            .map(|run| {
                let commit = run.source.map(|at| drawn.source[at].commit.clone());
                (run.lines.clone(), commit.unwrap_or_default())
            })
            .collect::<Vec<_>>()
    });
    assert_eq!(
        runs,
        [
            (0..1, "aaaaaaaa01".to_string()),
            (1..2, String::new()),
            (2..3, "aaaaaaaa01".to_string()),
            (3..4, "bbbbbbbb02".to_string()),
            (4..5, String::new()),
        ],
    );
    // To the line "five", which the second commit brought.
    ui.keys("alt-shift-b down down down enter");
    ui.cx.run_until_parked();
    let tree = ui.a11y();
    assert!(tree.contains("Commit bbbbbbbb02"), "{tree}");
    ui.click("margin-open-before");
    ui.cx.run_until_parked();
    assert_eq!(ui.on_screen("a.txt").as_deref(), Some("one\ntwo\nthree\n"));
    assert!(ui.banner("a.txt").starts_with("Old version, read-only"));
}

#[gpui::test]
fn a_margin_that_could_not_be_read_says_so_and_tries_again(cx: &mut TestAppContext) {
    let backend = committed();
    backend.fail_history(Some("the disk is gone"));
    let mut ui = open(&backend, cx);
    ui.edit("a.txt");
    assert_eq!(ui.changes("a.txt"), None);
    let tree = ui.a11y();
    assert!(tree.contains("couldn't be read"), "{tree}");
    assert!(!tree.contains("0 changes"), "{tree}");

    ui.keys("alt-shift-m");
    let tree = ui.a11y();
    assert!(tree.contains("the disk is gone"), "{tree}");
    backend.fail_history(None);
    ui.click("margin-retry");
    ui.cx.run_until_parked();
    assert_eq!(ui.changes("a.txt").expect("marks").len(), 3);
    assert!(!ui.shows("margin-retry"));
}

#[gpui::test]
fn a_file_without_a_commit_is_not_a_failure(cx: &mut TestAppContext) {
    let mut ui = open(&committed(), cx);
    ui.edit("new.txt");
    assert!(ui.margin_notes("new.txt").contains("isn't in a commit yet"));
    let failed = ui
        .margin("new.txt")
        .read_with(ui.cx, |margin, _| margin.failed());
    assert!(!failed);
}

#[gpui::test]
fn nothing_is_read_for_a_margin_nobody_sees(cx: &mut TestAppContext) {
    let backend = committed();
    let mut ui = open(&backend, cx);
    ui.edit("a.txt");
    assert_eq!(backend.calls("blame_at_head"), 0);
    ui.click("status-margin");
    ui.click("margin-side-off");
    ui.click("margin-overview");
    assert!(!ui.shows("margin-strip"));
    assert!(!ui.shows("overview"));
    let reads = backend.calls("text_at_head");
    ui.edit("new.txt");
    assert_eq!(backend.calls("text_at_head"), reads);
    ui.keys("alt-f5");
    assert!(ui.said().contains("Turn on Changes"), "{}", ui.said());
    ui.click("margin-side-names");
    ui.cx.run_until_parked();
    // The strip is as wide as names are, and the choice holds in both files.
    ui.edit("a.txt");
    let strip = ui.cx.debug_bounds("margin-strip").expect("strip");
    assert!(strip.size.width > px(100.));
    ui.keys("escape");
    assert!(!ui.shows("margin-options"));
}

#[gpui::test]
fn a_moved_branch_shows_after_a_refresh(cx: &mut TestAppContext) {
    let backend = committed();
    let mut ui = open(&backend, cx);
    ui.edit("a.txt");
    backend.commit(
        "cccccccc03",
        300,
        &[("a.txt", Some("one\nTWO\nthree\nfive\nsix\n"))],
    );
    ui.keys("f5");
    ui.cx.run_until_parked();
    assert_eq!(ui.changes("a.txt"), Some(vec![]));
}

fn numbered(count: usize) -> String {
    (0..count).map(|line| format!("line {line}\n")).collect()
}

#[gpui::test]
fn a_long_file_is_lined_up_behind_the_typing(cx: &mut TestAppContext) {
    let text = numbered(3_000);
    let backend = InMemoryExplorerBackend::new([("long.txt", text.clone())]);
    backend.commit("aaaaaaaa01", 100, &[("long.txt", Some(&text))]);
    let mut ui = open(&backend, cx);
    ui.edit("long.txt");
    assert_eq!(ui.changes("long.txt"), Some(vec![]));
    ui.type_text("a");
    ui.type_text("b");
    ui.wait(PACE);
    let one = vec![(ChangeKind::Modified, 0, 1)];
    assert_eq!(ui.changes("long.txt"), Some(one));
}

#[gpui::test]
fn a_file_too_long_to_mark_says_so(cx: &mut TestAppContext) {
    let text = "x\n".repeat(80_001);
    let backend = InMemoryExplorerBackend::new([("long.txt", text.clone())]);
    backend.commit("aaaaaaaa01", 100, &[("long.txt", Some(&text))]);
    let mut ui = open(&backend, cx);
    ui.edit("long.txt");
    ui.wait(PACE);
    assert_eq!(ui.changes("long.txt"), None);
    assert!(ui.margin_notes("long.txt").contains("over 80,000 lines"));
}

#[gpui::test]
fn the_overview_goes_to_the_place_clicked(cx: &mut TestAppContext) {
    let backend = InMemoryExplorerBackend::new([("long.txt", numbered(1_000))]);
    let mut ui = open(&backend, cx);
    ui.edit("long.txt");
    let ruler = ui.cx.debug_bounds("overview").expect("overview");
    ui.cx.simulate_click(ruler.center(), Modifiers::default());
    let editor = ui.editor(0, "long.txt");
    let top = editor.read_with(ui.cx, |editor, _| editor.top_line());
    assert!((400..500).contains(&top), "{top}");
    assert_eq!(ui.head(0, "long.txt"), (0, 0), "the cursor stays");
    let end = point(ruler.center().x, ruler.bottom() - px(1.));
    ui.drag(ruler.center(), end);
    let top = editor.read_with(ui.cx, |editor, _| editor.top_line());
    assert!(top > 900, "{top}");
}

// History

#[gpui::test]
fn older_and_newer_step_through_versions_in_place(cx: &mut TestAppContext) {
    let mut ui = open(&committed(), cx);
    ui.edit("a.txt");
    ui.type_text("draft ");
    let draft = ui.text("a.txt");
    ui.keys("alt-shift-h");
    ui.cx.run_until_parked();
    assert!(ui.a11y().contains("2 commits changed this file"));

    ui.click("history-older");
    ui.cx.run_until_parked();
    let newest = "one\ntwo\nthree\nfour\nfive\n";
    assert_eq!(ui.on_screen("a.txt").as_deref(), Some(newest));
    assert!(ui.banner("a.txt").starts_with("Newest commit, read-only"));
    ui.keys("alt-shift-[");
    ui.cx.run_until_parked();
    assert_eq!(ui.on_screen("a.txt").as_deref(), Some("one\ntwo\nthree\n"));
    assert!(ui.a11y().contains("Version 2 of 2"));
    ui.keys("alt-{");
    assert_eq!(ui.said(), "There is no older version.");

    // An old version cannot be written to, and the draft is as it was.
    ui.click("code-editor");
    ui.type_text("nope");
    assert_eq!(ui.on_screen("a.txt").as_deref(), Some("one\ntwo\nthree\n"));
    ui.keys("ctrl-s");
    assert!(ui.notice().unwrap_or_default().contains("old version"));
    assert_eq!(ui.text("a.txt"), draft);
    assert!(ui.is_dirty("a.txt"));
    ui.click("back-to-current");
    assert_eq!(ui.on_screen("a.txt").as_deref(), Some(draft.as_str()));
    ui.type_text("more ");
    assert!(
        ui.text("a.txt").starts_with("draft more "),
        "typing goes on"
    );
}

#[gpui::test]
fn a_narrow_pane_puts_the_history_below_the_file(cx: &mut TestAppContext) {
    let mut ui = open(&committed(), cx);
    ui.cx.simulate_resize(size(px(1400.), px(700.)));
    ui.edit("a.txt");
    ui.keys("alt-shift-h");
    ui.cx.run_until_parked();
    ui.keys("end enter");
    ui.cx.run_until_parked();
    let bounds = |ui: &mut Harness, name| ui.cx.debug_bounds(name).expect("drawn");
    let (list, bar) = (
        bounds(&mut ui, "file-history"),
        bounds(&mut ui, "old-version"),
    );
    assert!(list.left() >= bar.right(), "beside it where there is room");

    ui.cx.simulate_resize(size(px(640.), px(700.)));
    ui.cx.run_until_parked();
    let list = bounds(&mut ui, "file-history");
    let bar = bounds(&mut ui, "old-version");
    assert!(list.top() > bar.bottom(), "below it where there is not");
    assert_eq!(list.size.width, bar.size.width);
    let close = bounds(&mut ui, "history-close");
    assert!(close.right() <= list.right(), "Close stays in reach");
    // The line saying this is an old version has the pane's width to itself.
    let text = bounds(&mut ui, "old-version-text");
    let back = bounds(&mut ui, "back-to-current");
    assert!(text.size.width > bar.size.width * 0.9);
    assert!(back.top() >= text.bottom());
    ui.click("back-to-current");
    assert!(ui.banner("a.txt").is_empty());
}

#[gpui::test]
fn the_list_works_from_the_keyboard_and_marks_what_is_shown(cx: &mut TestAppContext) {
    let mut ui = open(&committed(), cx);
    ui.edit("a.txt");
    ui.keys("alt-shift-h");
    ui.cx.run_until_parked();
    ui.keys("end enter");
    ui.cx.run_until_parked();
    assert_eq!(ui.on_screen("a.txt").as_deref(), Some("one\ntwo\nthree\n"));
    ui.keys("home enter");
    assert!(ui.banner("a.txt").is_empty());
    ui.click("history-row-1");
    ui.cx.run_until_parked();
    assert!(ui.banner("a.txt").contains("bbbbbbb"));
    ui.click("history-list");
    ui.keys("escape");
    assert!(!ui.shows("file-history"));
    ui.type_text("Q");
    assert!(ui.text("a.txt").contains('Q'), "typing goes on");
    ui.keys("backspace");
    assert_eq!(
        ui.on_screen("a.txt").as_deref(),
        Some("one\nTWO\nthree\nfive\nsix\n"),
        "closing the list ends the visit"
    );
}

#[gpui::test]
fn an_old_version_marks_what_its_commit_changed(cx: &mut TestAppContext) {
    let mut ui = open(&committed(), cx);
    ui.edit("a.txt");
    ui.keys("alt-shift-[");
    ui.cx.run_until_parked();
    let group = ui.group(0);
    let editor = ui
        .view
        .read_with(ui.cx, |view, cx| view.shown_editor(group, "a.txt", cx))
        .expect("editor");
    let marks = editor.read_with(ui.cx, |editor, cx| {
        let margin = editor.margin().read(cx);
        let drawn = margin.changes().expect("marks");
        drawn
            .marks
            .iter()
            .map(|m| (m.kind, m.lines.clone()))
            .collect::<Vec<_>>()
    });
    assert_eq!(marks, [(ChangeKind::Added, 3..5)]);
    ui.keys("alt-f5");
    let head = editor.read_with(ui.cx, |editor, cx| editor.selection(cx).head);
    assert_eq!(head.line, 3, "changes are stepped through in the version");
}

#[gpui::test]
fn a_rename_and_a_deletion_are_followed(cx: &mut TestAppContext) {
    let backend = InMemoryExplorerBackend::new([("new.txt", "a\nb\n")]);
    backend.commit("aaaaaaaa01", 100, &[("old.txt", Some("a\n"))]);
    backend.commit_rename("bbbbbbbb02", 200, "old.txt", "new.txt", "a\n");
    backend.commit("cccccccc03", 300, &[("new.txt", None)]);
    backend.commit("dddddddd04", 400, &[("new.txt", Some("a\nb\n"))]);
    let mut ui = open(&backend, cx);
    ui.edit("new.txt");
    ui.keys("alt-shift-h");
    ui.cx.run_until_parked();
    assert!(ui.a11y().contains("Renamed from, old.txt"));
    ui.keys("alt-shift-[ alt-shift-[");
    ui.cx.run_until_parked();
    assert!(ui.a11y().contains("This commit deleted the file."));
    ui.keys("alt-shift-[ alt-shift-[");
    ui.cx.run_until_parked();
    assert_eq!(ui.on_screen("new.txt").as_deref(), Some("a\n"));
    let entry = ui
        .history("new.txt")
        .read_with(ui.cx, |history, _| history.selected().cloned());
    assert_eq!(entry.expect("entry").path, "old.txt");
}

#[gpui::test]
fn a_history_that_could_not_be_read_is_not_an_empty_one(cx: &mut TestAppContext) {
    let backend = committed();
    let mut ui = open(&backend, cx);
    ui.edit("a.txt");
    backend.fail_history(Some("the disk is gone"));
    ui.keys("alt-shift-h");
    ui.cx.run_until_parked();
    let tree = ui.a11y();
    assert!(tree.contains("Couldn't read this file's history"), "{tree}");
    assert!(!tree.contains("No commits"), "{tree}");
    backend.fail_history(None);
    ui.click("history-retry");
    ui.cx.run_until_parked();
    assert!(ui.a11y().contains("2 commits changed this file"));

    // A list already read stays, and says it may be out of date.
    backend.fail_history(Some("the disk is gone"));
    ui.keys("f5");
    ui.cx.run_until_parked();
    let tree = ui.a11y();
    assert!(tree.contains("may be out of date"), "{tree}");
    assert!(tree.contains("2 commits changed this file"), "{tree}");

    // A version that cannot be read is under its own banner, not blank.
    ui.click("history-row-1");
    ui.cx.run_until_parked();
    assert!(ui
        .a11y()
        .contains("Could not open this file. the disk is gone"));

    backend.fail_history(None);
    ui.edit("new.txt");
    ui.keys("alt-shift-h");
    ui.cx.run_until_parked();
    assert!(ui.a11y().contains("No commits have changed this file yet."));
}

#[gpui::test]
fn only_the_last_version_asked_for_is_shown(cx: &mut TestAppContext) {
    let mut ui = open(&committed(), cx);
    ui.edit("a.txt");
    ui.keys("alt-shift-h");
    ui.cx.run_until_parked();
    let history = ui.history("a.txt");
    history.update(ui.cx, |history, cx| {
        let entries = history.entries().to_vec();
        history.select(entries[1].clone(), cx);
        history.select(entries[0].clone(), cx);
    });
    assert!(ui.banner("a.txt").starts_with("Opening version 1 of 2"));
    ui.cx.run_until_parked();
    assert!(ui.banner("a.txt").contains("bbbbbbb"));

    // Back to current also drops a version still being read.
    history.update(ui.cx, |history, cx| {
        let entry = history.entries()[1].clone();
        history.select(entry, cx);
        history.back_to_current(cx);
    });
    ui.cx.run_until_parked();
    assert!(ui.banner("a.txt").is_empty());
}

#[gpui::test]
fn a_long_history_is_read_in_pages_that_fit(cx: &mut TestAppContext) {
    let backend = InMemoryExplorerBackend::new([("a.txt", "now\n")]);
    let count = PAGE + 30;
    for at in 0..count {
        let id = format!("{at:010}");
        backend.commit(&id, at as i64, &[("a.txt", Some(&format!("{at}\n")))]);
    }
    let mut ui = open(&backend, cx);
    ui.edit("a.txt");
    ui.keys("alt-shift-h");
    ui.cx.run_until_parked();
    let history = ui.history("a.txt");
    let read = |ui: &mut Harness| history.read_with(ui.cx, |it, _| it.entries().len());
    assert_eq!(read(&mut ui), PAGE);
    assert!(ui.a11y().contains("100+ commits"));
    // The branch moves on; the next page still follows the first.
    backend.commit("later", 9_999, &[("a.txt", Some("later\n"))]);
    ui.keys("end");
    ui.cx.run_until_parked();
    assert_eq!(read(&mut ui), count);
    let ids = history.read_with(ui.cx, |history, _| {
        let ids = history.entries().iter().map(|entry| entry.commit.clone());
        ids.collect::<Vec<_>>()
    });
    let expected: Vec<String> = (0..count).rev().map(|at| format!("{at:010}")).collect();
    assert_eq!(ids, expected);
    ui.keys("f5");
    ui.cx.run_until_parked();
    assert_eq!(read(&mut ui), count, "a refresh reads as far as before");
}

#[gpui::test]
fn a_version_opens_where_the_reader_was(cx: &mut TestAppContext) {
    let text = numbered(500);
    let old = format!("{}{text}", "earlier\n".repeat(50));
    let backend = InMemoryExplorerBackend::new([("a.txt", text)]);
    backend.commit("aaaaaaaa01", 100, &[("a.txt", Some(&old))]);
    let mut ui = open(&backend, cx);
    ui.edit("a.txt");
    let editor = ui.editor(0, "a.txt");
    editor.update(ui.cx, |editor, cx| {
        editor
            .scroll_handle()
            .scroll_to_item_strict(200, ScrollStrategy::Top);
        cx.notify();
    });
    ui.cx.run_until_parked();
    ui.keys("alt-shift-[");
    ui.cx.run_until_parked();
    let group = ui.group(0);
    let top = ui.view.read_with(ui.cx, |view, cx| {
        let shown = view.shown_editor(group, "a.txt", cx).expect("editor");
        shown.read(cx).top_line()
    });
    assert_eq!(top, 250);
}

#[gpui::test]
fn code_from_an_old_version_is_sent_as_such(cx: &mut TestAppContext) {
    let backend = committed();
    backend.add_agent("one", "One");
    let mut ui = open(&backend, cx);
    ui.edit("a.txt");
    ui.keys("alt-shift-[");
    ui.cx.run_until_parked();
    ui.click("code-editor");
    ui.keys("ctrl-home shift-end ctrl-shift-a");
    ui.cx.run_until_parked();
    ui.click("agent-choice");
    ui.cx.run_until_parked();
    let sent = backend.sent();
    assert!(
        sent[0].1.starts_with("a.txt (as of bbbbbbb):1\n"),
        "{sent:?}"
    );
}

#[gpui::test]
fn a_save_that_was_not_checked_says_so(cx: &mut TestAppContext) {
    let backend = committed();
    backend.note_saves("Saved, but not checked.");
    let mut ui = open(&backend, cx);
    ui.edit("a.txt");
    ui.type_text("x");
    ui.keys("ctrl-s");
    ui.cx.run_until_parked();
    assert!(!ui.is_dirty("a.txt"));
    assert_eq!(ui.notice().as_deref(), Some("Saved, but not checked."));
}

#[gpui::test]
fn tab_reaches_the_margin_and_the_history(cx: &mut TestAppContext) {
    let mut ui = open(&committed(), cx);
    ui.edit("a.txt");
    ui.keys("alt-shift-b");
    let mut names = Vec::new();
    for _ in 0..30 {
        let tree: serde_json::Value = serde_json::from_str(&ui.a11y()).expect("JSON");
        let on = tree["gpui_focus"].as_str().expect("a focus").to_string();
        let label = tree["nodes"][&on]["aria"]["label"].as_str();
        names.push(label.unwrap_or_default().to_string());
        ui.keys("tab");
    }
    for expected in [
        "Changes beside the code",
        "Margin: changes",
        "Commits that changed this file",
        "Filter files",
        "Files in ",
    ] {
        assert!(
            names.iter().any(|name| name.starts_with(expected)),
            "no {expected} in {names:?}"
        );
    }
}
