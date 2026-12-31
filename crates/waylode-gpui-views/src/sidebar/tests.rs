// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The sidebar driven through its real input paths in a headless window.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use gpui::{
    point, px, size, Entity, Focusable, Modifiers, ScrollDelta, ScrollEvent, TestAppContext,
    VisualTestContext,
};

use super::model::{Branch, Change, Tag};
use super::{bind_keys, Churn, Read, SidebarEvent, SidebarState, SidebarView};

struct Harness<'a> {
    view: Entity<SidebarView>,
    events: Rc<RefCell<Vec<SidebarEvent>>>,
    cx: &'a mut VisualTestContext,
}

fn branch(name: &str, tip: &str) -> Branch {
    Branch {
        name: name.to_string(),
        tip: tip.to_string(),
        ..Branch::default()
    }
}

fn change(path: &str, code: &str) -> Change {
    Change {
        path: path.to_string(),
        code: code.to_string(),
        is_staged: !code.starts_with([' ', '?']),
        ..Change::default()
    }
}

/// Two files, one of them on both sides, and `count` branches in no folder.
fn state(count: usize) -> SidebarState {
    let branches = (0..count).map(|at| branch(&format!("b{at:04}"), "t"));
    SidebarState {
        changes: Read::Ready(vec![change("src/a.rs", "MM"), change("new.txt", "??")]),
        branches: Read::Ready(branches.collect()),
        tags: Read::Ready(Vec::new()),
        tags_truncated: false,
    }
}

fn open(state: SidebarState, cx: &mut TestAppContext) -> Harness<'_> {
    cx.update(bind_keys);
    cx.update(crate::explorer::bind_keys);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut view = SidebarView::new(cx);
        view.set_state(state, cx);
        window.focus(&view.focus_handle(cx), cx);
        view
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    let seen = events.clone();
    cx.update(|_, cx| {
        cx.subscribe(&view, move |view, event: &SidebarEvent, cx| {
            if let SidebarEvent::SetPinned { name, pinned } = event {
                view.update(cx, |view, cx| view.set_pinned(name, *pinned, cx));
            }
            seen.borrow_mut().push(event.clone());
        })
        .detach();
    });
    cx.simulate_resize(size(px(700.), px(500.)));
    cx.run_until_parked();
    Harness { view, events, cx }
}

impl Harness<'_> {
    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    fn click(&mut self, selector: &'static str) {
        let at = self.cx.debug_bounds(selector).expect(selector).center();
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn set(&mut self, state: SidebarState) {
        self.view
            .update(self.cx, |view, cx| view.set_state(state, cx));
        self.cx.run_until_parked();
    }

    fn wheel(&mut self, y: f32) {
        let list = self.cx.debug_bounds("sidebar-list").expect("list");
        self.cx.simulate_event(ScrollEvent {
            position: list.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(y))),
            ..Default::default()
        });
        self.cx.run_until_parked();
    }

    fn last(&self) -> Option<SidebarEvent> {
        self.events.borrow().last().cloned()
    }

    /// Whether the pixels of the list from top to bottom are all rows. This is
    /// the fault the native sidebar is for: a list scrolled to nothing.
    fn is_filled(&mut self, rows: usize) -> bool {
        let list = self.cx.debug_bounds("sidebar-list").expect("list");
        let drawn = (0..rows).filter_map(|at| {
            let name: &'static str = Box::leak(format!("sidebar-row-{at}").into_boxed_str());
            self.cx.debug_bounds(name)
        });
        let mut y = list.top();
        for row in drawn {
            if row.top() <= y + px(0.5) {
                y = y.max(row.bottom());
            }
        }
        y >= list.bottom()
    }
}

fn selects(name: &str) -> Option<SidebarEvent> {
    Some(SidebarEvent::SelectRef {
        name: name.to_string(),
    })
}

#[gpui::test]
fn a_file_on_both_sides_opens_from_each(cx: &mut TestAppContext) {
    // Staged, a.rs, Changes, a.rs, new.txt, Local, b0000.
    let mut ui = open(state(1), cx);
    for (row, staged) in [("sidebar-row-1", true), ("sidebar-row-3", false)] {
        ui.click(row);
        let path = "src/a.rs".to_string();
        assert_eq!(ui.last(), Some(SidebarEvent::OpenChange { path, staged }));
    }
    ui.click("sidebar-row-6");
    assert_eq!(ui.last(), selects("b0000"));
    // A head folds what is under it.
    ui.click("sidebar-row-0");
    ui.click("sidebar-row-5");
    assert_eq!(ui.last(), selects("b0000"));
}

#[gpui::test]
fn a_long_list_is_filled_wherever_it_is_scrolled(cx: &mut TestAppContext) {
    let mut ui = open(state(3000), cx);
    assert!(ui.is_filled(3006));
    for by in [-700., -41., -60_000., 9000., -1_000_000., 333.] {
        ui.wheel(by);
        assert!(ui.is_filled(3006), "after {by}");
    }
    // Rows that go take the end of the list with them.
    ui.wheel(-1_000_000.);
    ui.set(state(40));
    assert!(ui.is_filled(46), "after most rows went");
    let drawn = ui.view.read_with(ui.cx, |view, _| view.in_sight_count());
    assert!(drawn < 80, "{drawn} rows are made for one screen");
}

#[gpui::test]
fn the_keyboard_reaches_every_row_and_shows_it(cx: &mut TestAppContext) {
    let mut ui = open(state(3000), cx);
    ui.keys("end enter");
    assert_eq!(ui.last(), selects("b2999"));
    let (list, row) = (
        ui.cx.debug_bounds("sidebar-list").expect("list"),
        ui.cx.debug_bounds("sidebar-row-3005").expect("row"),
    );
    assert!(row.bottom() <= list.bottom() + px(1.) && row.top() >= list.top());
    ui.keys("up up enter");
    assert_eq!(ui.last(), selects("b2997"));
    // Out to the head, and shut.
    ui.keys("left left");
    assert!(ui.cx.debug_bounds("sidebar-row-6").is_none());
    ui.keys("right down enter");
    assert_eq!(ui.last(), selects("b0000"));
}

#[gpui::test]
fn new_rows_above_do_not_move_what_is_read(cx: &mut TestAppContext) {
    let mut ui = open(state(200), cx);
    ui.wheel(-2000.);
    let top = |ui: &mut Harness| {
        let list = ui.cx.debug_bounds("sidebar-list").expect("list").top();
        ui.view
            .read_with(ui.cx, |view, _| view.top_row_for_test(list))
    };
    let before = top(&mut ui);
    let mut more = state(200);
    if let Read::Ready(changes) = &mut more.changes {
        changes.splice(0..0, (0..9).map(|at| change(&format!("x{at}"), "??")));
    }
    // Every branch has another place in its list, too.
    if let Read::Ready(branches) = &mut more.branches {
        branches.splice(0..0, (0..7).map(|at| branch(&format!("a{at}"), "t")));
    }
    ui.set(more);
    assert_eq!(top(&mut ui), before);
}

#[gpui::test]
fn the_filter_and_tabs_narrow_files_and_branches(cx: &mut TestAppContext) {
    let mut ui = open(state(30), cx);
    ui.keys("/");
    ui.cx.simulate_input("b0007");
    ui.cx.run_until_parked();
    // Both file heads stay with "0 of n"; then Local and its one branch.
    ui.click("sidebar-row-3");
    assert_eq!(ui.last(), selects("b0007"));
    assert!(ui.cx.debug_bounds("sidebar-row-4").is_none());
}

#[gpui::test]
fn a_pin_makes_a_section_and_goes_again(cx: &mut TestAppContext) {
    let mut ui = open(state(3), cx);
    ui.click("sidebar-row-7");
    ui.keys("p");
    // Staged, a.rs, Changes, a.rs, new.txt, Pinned, b0001, Local...
    ui.click("sidebar-row-6");
    assert_eq!(ui.last(), selects("b0001"));
    ui.keys("p");
    ui.click("sidebar-row-6");
    assert_eq!(ui.last(), selects("b0000"));
}

#[gpui::test]
fn sizes_stay_until_a_branch_moves(cx: &mut TestAppContext) {
    let mut ui = open(state(2), cx);
    let churn = |ui: &mut Harness| {
        ui.view
            .read_with(ui.cx, |view, _| match &view.state().branches {
                Read::Ready(list) => (list.iter().map(|b| b.churn).collect(), view.needs_churn()),
                other => panic!("{other:?}"),
            })
    };
    assert_eq!(churn(&mut ui), (vec![None, None], true));
    let sizes = HashMap::from([("b0000".to_string(), (3, 1))]);
    ui.view.update(ui.cx, |view, cx| {
        view.set_churn(
            Ok(Churn {
                sizes,
                is_all: true,
            }),
            cx,
        )
    });
    ui.set(state(2));
    // One that was never measured is not zero.
    assert_eq!(churn(&mut ui), (vec![Some((3, 1)), None], false));
    let mut moved = state(2);
    moved.branches = Read::Ready(vec![branch("b0000", "new"), branch("b0001", "t")]);
    ui.set(moved);
    assert_eq!(churn(&mut ui), (vec![None, None], true));
    ui.view
        .update(ui.cx, |view, cx| view.set_churn(Err("no".into()), cx));
    assert!(churn(&mut ui).1, "a failed read is tried again");
}

#[gpui::test]
fn a_failed_read_says_so_beside_what_was_read(cx: &mut TestAppContext) {
    let mut broken = state(1);
    broken.branches = Read::Failed("locked".into());
    broken.tags = Read::Ready(vec![Tag {
        name: "v1".into(),
        ..Tag::default()
    }]);
    broken.tags_truncated = true;
    let ui = open(broken, cx);
    let notes = ui.view.read_with(ui.cx, |view, _| view.notes_for_test());
    assert_eq!(
        notes,
        [
            "Older tags are not listed",
            "Branches could not be read: locked"
        ]
    );
}
