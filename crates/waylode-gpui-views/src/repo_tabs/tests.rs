// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The strip driven through its real input paths in a headless window. These
//! check layout and behaviour, not pixels.

use gpui::{
    point, px, size, Entity, Focusable, KeyUpEvent, Keystroke, Modifiers, MouseButton,
    MouseDownEvent, MouseUpEvent, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext,
};

use super::model::{stack_key, RepoTab, StripState};
use super::{bind_keys, RepoTabsEvent, RepoTabsView};

struct Harness<'a> {
    view: Entity<RepoTabsView>,
    cx: &'a mut VisualTestContext,
}

fn tab(at: usize) -> RepoTab {
    RepoTab {
        id: format!("t{at}"),
        path: format!("/code/repository-{at}"),
        label: format!("repository-{at}"),
        active: at == 0,
        ..RepoTab::default()
    }
}

fn tabs(count: usize) -> StripState {
    StripState {
        tabs: (0..count).map(tab).collect(),
        stacking: true,
        ..StripState::default()
    }
}

/// Opens the strip with a host that does what it is asked, as the app's does.
fn open(state: StripState, cx: &mut TestAppContext) -> Harness<'_> {
    cx.update(bind_keys);
    cx.update(crate::explorer::bind_keys);
    let (view, cx) = cx.add_window_view(|window, cx| {
        let view = RepoTabsView::new(state, cx);
        window.focus(&view.focus_handle(cx), cx);
        view
    });
    cx.update(|_, cx| {
        let host = |view: Entity<RepoTabsView>, event: &RepoTabsEvent, cx: &mut gpui::App| {
            let mut state = view.read(cx).state().clone();
            state.apply(event);
            view.update(cx, |view, cx| view.set_state(state, cx));
        };
        cx.subscribe(&view, host).detach();
    });
    let mut ui = Harness { view, cx };
    ui.resize(900.);
    ui
}

impl Harness<'_> {
    fn resize(&mut self, width: f32) {
        self.cx.simulate_resize(size(px(width), px(600.)));
        self.cx.run_until_parked();
    }

    fn state(&mut self) -> StripState {
        self.view.read_with(self.cx, |view, _| view.state().clone())
    }

    fn active(&mut self) -> Option<String> {
        self.state().active_id().cloned()
    }

    fn has(&mut self, selector: &'static str) -> bool {
        self.cx.debug_bounds(selector).is_some()
    }

    fn click(&mut self, selector: &'static str) {
        let bounds = self.cx.debug_bounds(selector);
        let at = bounds
            .unwrap_or_else(|| panic!("{selector} is not drawn"))
            .center();
        self.cx.simulate_click(at, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn keys(&mut self, keys: &str) {
        self.cx.simulate_keystrokes(keys);
        self.cx.run_until_parked();
    }

    fn wheel(&mut self, y: f32) {
        let strip = self.cx.debug_bounds("repo-tabs").expect("strip");
        self.cx.simulate_event(ScrollEvent {
            position: strip.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(y))),
            ..Default::default()
        });
        self.cx.run_until_parked();
    }

    /// Whether the whole of an item is inside the strip, so it can be seen.
    fn is_shown(&mut self, item: &'static str) -> bool {
        let strip = self.cx.debug_bounds("repo-tabs").expect("strip");
        let item = self.cx.debug_bounds(item).expect("item");
        item.left() >= strip.left() - px(1.) && item.right() <= strip.right() + px(1.)
    }

    /// How many repositories the "N more" menu lists. Opens and closes it.
    fn more(&mut self) -> usize {
        if !self.has("repo-overflow") {
            return 0;
        }
        self.click("repo-overflow");
        let rows = [
            "repo-overflow-row-0",
            "repo-overflow-row-1",
            "repo-overflow-row-2",
            "repo-overflow-row-3",
            "repo-overflow-row-4",
            "repo-overflow-row-5",
            "repo-overflow-row-6",
            "repo-overflow-row-7",
            "repo-overflow-row-8",
            "repo-overflow-row-9",
            "repo-overflow-row-10",
            "repo-overflow-row-11",
        ];
        let count = rows.into_iter().take_while(|row| self.has(row)).count();
        self.click("repo-overflow");
        assert!(
            !self.has("repo-overflow-menu"),
            "the button closes its menu"
        );
        count
    }
}

#[gpui::test]
fn a_strip_that_fits_has_no_more_button(cx: &mut TestAppContext) {
    let mut ui = open(tabs(2), cx);
    assert!(ui.is_shown("repo-tab-0") && ui.is_shown("repo-tab-1"));
    assert!(!ui.has("repo-overflow"));
}

#[gpui::test]
fn the_count_follows_the_window_with_no_other_input(cx: &mut TestAppContext) {
    let mut ui = open(tabs(12), cx);
    let wide = ui.more();
    assert!(wide > 0, "twelve must not fit");
    ui.resize(500.);
    let narrow = ui.more();
    assert!(
        narrow > wide,
        "{narrow} hidden when narrow, {wide} when wide"
    );
    ui.resize(4000.);
    assert_eq!(ui.more(), 0);
}

#[gpui::test]
fn every_hidden_tab_is_in_the_menu_after_a_scroll(cx: &mut TestAppContext) {
    let mut ui = open(tabs(12), cx);
    ui.wheel(-20_000.);
    assert!(ui.is_shown("repo-tab-11") && !ui.is_shown("repo-tab-0"));
    let tabs = [
        "repo-tab-0",
        "repo-tab-1",
        "repo-tab-2",
        "repo-tab-3",
        "repo-tab-4",
        "repo-tab-5",
        "repo-tab-6",
        "repo-tab-7",
        "repo-tab-8",
        "repo-tab-9",
        "repo-tab-10",
        "repo-tab-11",
    ];
    let hidden = tabs.into_iter().filter(|tab| !ui.is_shown(tab)).count();
    assert_eq!(ui.more(), hidden);
    // From the left again the first hidden one is the first on the strip.
    ui.click("repo-overflow");
    ui.click("repo-overflow-row-0");
    assert_eq!(ui.active().as_deref(), Some("t0"));
}

#[gpui::test]
fn choosing_a_hidden_tab_shows_it(cx: &mut TestAppContext) {
    let mut ui = open(tabs(12), cx);
    assert!(!ui.is_shown("repo-tab-11"));
    ui.click("repo-overflow");
    ui.keys("end enter");
    assert_eq!(ui.active().as_deref(), Some("t11"));
    assert!(ui.is_shown("repo-tab-11"));
    assert!(!ui.has("repo-overflow-menu"));
}

#[gpui::test]
fn choosing_the_active_tab_from_the_menu_brings_it_back(cx: &mut TestAppContext) {
    let mut ui = open(tabs(12), cx);
    ui.wheel(-20_000.);
    assert!(
        !ui.is_shown("repo-tab-0"),
        "the active tab is scrolled away"
    );
    ui.click("repo-overflow");
    ui.keys("enter");
    assert!(ui.is_shown("repo-tab-0"));
}

#[gpui::test]
fn a_strip_scrolled_by_hand_stays_through_a_status_change(cx: &mut TestAppContext) {
    let mut ui = open(tabs(12), cx);
    ui.wheel(-20_000.);
    let offset = |ui: &mut Harness| ui.view.read_with(ui.cx, |view, _| view.scroll_offset());
    let before = offset(&mut ui);
    let mut state = ui.state();
    state.tabs[0].dirty = true;
    ui.view.update(ui.cx, |view, cx| view.set_state(state, cx));
    ui.cx.run_until_parked();
    assert_eq!(offset(&mut ui), before);
    assert!(!ui.is_shown("repo-tab-0"));

    let mut state = ui.state();
    state.activate("t1");
    ui.view.update(ui.cx, |view, cx| view.set_state(state, cx));
    ui.cx.run_until_parked();
    assert!(ui.is_shown("repo-tab-1"));
}

#[gpui::test]
fn the_menu_closes_when_told_to_or_when_nothing_is_hidden(cx: &mut TestAppContext) {
    let mut ui = open(tabs(12), cx);
    ui.click("repo-overflow");
    assert!(ui.has("repo-overflow-menu"));
    ui.keys("escape");
    assert!(!ui.has("repo-overflow-menu"));
    // The keys go back to the strip.
    ui.keys("right enter");
    assert_eq!(ui.active().as_deref(), Some("t1"));

    ui.click("repo-overflow");
    ui.cx
        .simulate_click(point(px(20.), px(500.)), Modifiers::default());
    ui.cx.run_until_parked();
    assert!(!ui.has("repo-overflow-menu"), "a press elsewhere closes it");

    ui.click("repo-overflow");
    ui.resize(4000.);
    assert!(!ui.has("repo-overflow-menu") && !ui.has("repo-overflow"));
    ui.keys("home enter");
    assert_eq!(ui.active().as_deref(), Some("t0"));
}

#[gpui::test]
fn arrow_keys_move_without_opening_and_bring_the_tab_into_view(cx: &mut TestAppContext) {
    let mut ui = open(tabs(12), cx);
    ui.keys("end");
    assert!(ui.is_shown("repo-tab-11"));
    assert_eq!(ui.active().as_deref(), Some("t0"));
    ui.keys("right");
    assert!(ui.is_shown("repo-tab-0"), "past the end is the start");
    ui.keys("left space");
    assert_eq!(ui.active().as_deref(), Some("t11"));
}

#[gpui::test]
fn tabs_close_by_button_middle_click_and_key(cx: &mut TestAppContext) {
    let mut ui = open(tabs(5), cx);
    ui.click("repo-tab-close-4");
    assert_eq!(ui.state().tabs.len(), 4);
    let active = ui.active();
    assert_eq!(active.as_deref(), Some("t0"), "the button does not open");
    ui.click("repo-tab-close-0");
    assert_eq!(ui.state().tabs[0].id, "t1");
    assert_eq!(ui.active().as_deref(), Some("t1"), "the next one is shown");

    let position = ui.cx.debug_bounds("repo-tab-1").expect("tab").center();
    ui.cx.simulate_event(MouseDownEvent {
        button: MouseButton::Middle,
        position,
        click_count: 1,
        ..Default::default()
    });
    ui.cx.simulate_event(MouseUpEvent {
        button: MouseButton::Middle,
        position,
        click_count: 1,
        ..Default::default()
    });
    ui.cx.run_until_parked();
    let ids = |ui: &mut Harness| -> Vec<String> {
        ui.state().tabs.into_iter().map(|tab| tab.id).collect()
    };
    assert_eq!(ids(&mut ui), ["t1", "t3"]);

    ui.keys("home delete");
    assert_eq!(ids(&mut ui), ["t3"]);
    // The keys are on the tab that took its place.
    ui.keys("enter");
    assert_eq!(ui.active().as_deref(), Some("t3"));
}

#[gpui::test]
fn a_group_head_hides_and_shows_its_tabs(cx: &mut TestAppContext) {
    let mut state = tabs(4);
    state.tabs[1].group = Some("work".into());
    state.tabs[2].group = Some("work".into());
    let mut ui = open(state, cx);
    // t0, the head, t1, t2, t3.
    assert!(ui.has("repo-tab-4"));
    ui.click("repo-tab-1");
    assert!(ui.has("repo-tab-2") && !ui.has("repo-tab-3"));
    ui.keys("enter");
    assert!(ui.has("repo-tab-4"), "the keys stay on the head");
    ui.keys("-");
    assert!(!ui.has("repo-tab-3"));
}

#[gpui::test]
fn a_stack_is_one_tab_until_it_is_unfolded(cx: &mut TestAppContext) {
    let mut state = tabs(3);
    for at in [1, 2] {
        state.tabs[at].family = Some("/code/api/.git".into());
        state.tabs[at].family_root = Some("/code/repository-2".into());
    }
    let mut ui = open(state, cx);
    assert!(ui.has("repo-tab-1") && !ui.has("repo-tab-2"));
    ui.click("repo-tab-1");
    assert_eq!(ui.active().as_deref(), Some("t2"), "the primary checkout");

    ui.click("repo-stack-unfold-1");
    assert!(ui.has("repo-tab-3"));
    let key = stack_key(None, "/code/api/.git");
    assert!(ui.state().expanded_stacks.contains(&key));
    ui.click("repo-tab-1");
    assert!(!ui.has("repo-tab-2"), "an unfolded head folds");
}

#[gpui::test]
fn an_empty_strip_takes_keys_quietly(cx: &mut TestAppContext) {
    let mut ui = open(tabs(0), cx);
    ui.keys("right enter delete - +");
    assert!(ui.has("repo-strip") && !ui.has("repo-overflow"));
}

#[gpui::test]
fn the_menu_is_reached_from_the_strip_with_the_keyboard(cx: &mut TestAppContext) {
    let mut ui = open(tabs(12), cx);
    ui.keys("tab enter");
    // A button is pressed when the key comes up, which `keys` does not send.
    let keystroke = Keystroke::parse("enter").expect("key");
    ui.cx.simulate_event(KeyUpEvent { keystroke });
    ui.cx.run_until_parked();
    assert!(ui.has("repo-overflow-menu"));
    ui.keys("escape tab shift-tab right enter");
    assert_eq!(ui.active().as_deref(), Some("t1"), "back on the tabs");
}

#[gpui::test]
fn an_open_menu_stays_under_its_button_when_the_window_changes(cx: &mut TestAppContext) {
    let mut ui = open(tabs(12), cx);
    ui.click("repo-overflow");
    for width in [900., 620., 1100.] {
        ui.resize(width);
        let menu = ui.cx.debug_bounds("repo-overflow-menu").expect("menu");
        let button = ui.cx.debug_bounds("repo-overflow").expect("button");
        assert!(menu.top() >= button.bottom(), "{width}: covers its button");
        assert!(
            (menu.right() - button.right()).abs() < px(1.),
            "{width}: {menu:?} {button:?}"
        );
        assert!(menu.left() >= px(0.) && menu.right() <= px(width));
    }
}

impl Harness<'_> {
    fn order(&mut self) -> String {
        let ids = self
            .state()
            .tabs
            .iter()
            .map(|t| t.id.clone())
            .collect::<Vec<_>>();
        ids.join(" ")
    }

    fn at(&mut self, selector: &'static str, share: f32) -> gpui::Point<gpui::Pixels> {
        let bounds = self.cx.debug_bounds(selector).expect(selector);
        point(bounds.left() + bounds.size.width * share, bounds.center().y)
    }

    fn lift(&mut self, item: &'static str) {
        let from = self.at(item, 0.5);
        let left = MouseButton::Left;
        self.cx
            .simulate_mouse_down(from, left, Modifiers::default());
        self.cx
            .simulate_mouse_move(from + point(px(6.), px(0.)), left, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn hold(&mut self, over: &'static str, share: f32) {
        let to = self.at(over, share);
        self.cx
            .simulate_mouse_move(to, MouseButton::Left, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn drag(&mut self, item: &'static str, over: &'static str, share: f32) {
        self.lift(item);
        self.hold(over, share);
        let to = self.at(over, share);
        self.cx
            .simulate_mouse_up(to, MouseButton::Left, Modifiers::default());
        self.cx.run_until_parked();
    }

    fn menu(&mut self, item: &'static str) {
        let position = self.at(item, 0.5);
        self.cx
            .simulate_mouse_down(position, MouseButton::Right, Modifiers::default());
        self.cx
            .simulate_mouse_up(position, MouseButton::Right, Modifiers::default());
        self.cx.run_until_parked();
        assert!(self.has("repo-menu"), "no menu on {item}");
    }
}

fn grouped(groups: &[Option<&str>]) -> StripState {
    let mut state = tabs(groups.len());
    for (tab, group) in state.tabs.iter_mut().zip(groups) {
        tab.group = group.map(str::to_string);
    }
    state
}

#[gpui::test]
fn a_tab_is_dragged_to_either_side_of_another(cx: &mut TestAppContext) {
    let mut ui = open(tabs(3), cx);
    ui.drag("repo-tab-0", "repo-tab-2", 0.9);
    assert_eq!(ui.order(), "t1 t2 t0");
    ui.drag("repo-tab-2", "repo-tab-0", 0.1);
    assert_eq!(ui.order(), "t0 t1 t2");
    assert_eq!(ui.active().as_deref(), Some("t0"), "a drag opens nothing");
    // Beside itself, or let go off the strip, it stays.
    ui.drag("repo-tab-0", "repo-tab-1", 0.1);
    ui.lift("repo-tab-0");
    ui.hold("repo-tab-2", 0.9);
    assert!(ui.has("repo-drop-mark"));
    let below = point(px(300.), px(400.));
    ui.cx
        .simulate_mouse_move(below, MouseButton::Left, Modifiers::default());
    ui.cx
        .simulate_mouse_up(below, MouseButton::Left, Modifiers::default());
    ui.cx.run_until_parked();
    assert_eq!(ui.order(), "t0 t1 t2");
    assert!(!ui.has("repo-drop-mark"));
}

#[gpui::test]
fn a_drag_onto_a_group_joins_it_and_resting_on_a_collapsed_one_opens_it(cx: &mut TestAppContext) {
    let mut state = grouped(&[None, Some("work"), Some("work")]);
    state.set_group_open("work", false);
    let mut ui = open(state, cx);
    // t0, then the head.
    assert!(!ui.has("repo-tab-2"));
    ui.lift("repo-tab-0");
    ui.hold("repo-tab-1", 0.5);
    assert!(!ui.has("repo-tab-2"));
    ui.cx
        .executor()
        .advance_clock(std::time::Duration::from_millis(450));
    ui.cx.run_until_parked();
    assert!(ui.has("repo-tab-2"), "it opened under the drag");
    let head = ui.at("repo-tab-1", 0.5);
    ui.cx
        .simulate_mouse_up(head, MouseButton::Left, Modifiers::default());
    ui.cx.run_until_parked();
    let state = ui.state();
    assert!(state
        .tabs
        .iter()
        .all(|tab| tab.group.as_deref() == Some("work")));
}

#[gpui::test]
fn the_keyboard_moves_and_pins(cx: &mut TestAppContext) {
    let mut ui = open(tabs(3), cx);
    ui.keys("ctrl-shift-right ctrl-shift-right ctrl-shift-right");
    assert_eq!(ui.order(), "t1 t2 t0");
    ui.keys("ctrl-shift-left p");
    assert_eq!(ui.order(), "t1 t0 t2");
    assert!(ui.state().tabs[1].pinned);
}

#[gpui::test]
fn a_tab_menu_colours_groups_and_closes(cx: &mut TestAppContext) {
    let mut ui = open(tabs(4), cx);
    ui.menu("repo-tab-1");
    // Tab color, then the third one down from "No color".
    ui.keys("down right down down enter");
    assert_eq!(
        ui.state().tabs[1].color,
        Some(super::color::TabColor::Orange)
    );
    assert!(!ui.has("repo-menu"));

    // A new group, typed. Space and "p" are text there, not commands.
    ui.keys("right shift-f10 down down down down enter");
    ui.keys("enter");
    ui.cx.simulate_input("my p");
    ui.keys("enter");
    assert_eq!(ui.state().tabs[1].group.as_deref(), Some("my p"));

    ui.menu("repo-tab-0");
    ui.keys("end enter");
    assert_eq!(ui.order(), "t0", "tabs to the right are closed");
}

#[gpui::test]
fn a_menu_cannot_choose_what_does_nothing_and_leaves_by_escape(cx: &mut TestAppContext) {
    let mut ui = open(tabs(1), cx);
    ui.menu("repo-tab-0");
    let before = ui.state();
    // Both moves and both "close others" are off for one tab.
    ui.click("repo-menu-row-2");
    assert!(ui.has("repo-menu"));
    ui.keys("end");
    ui.keys("escape");
    assert!(!ui.has("repo-menu"));
    assert_eq!(ui.state(), before);
    ui.keys("p");
    assert!(ui.state().tabs[0].pinned, "the keys are back on the strip");
}

#[gpui::test]
fn a_group_is_renamed_with_its_colour_and_closed(cx: &mut TestAppContext) {
    let mut state = grouped(&[None, Some("work"), Some("work"), Some("side")]);
    state.set_group_color("work", Some(super::color::TabColor::Teal));
    let mut ui = open(state, cx);
    ui.menu("repo-tab-1");
    ui.keys("down down down down enter");
    ui.cx.simulate_input("play");
    ui.keys("enter");
    let state = ui.state();
    assert_eq!(state.groups(), ["play", "side"]);
    assert_eq!(
        state.group_colors.get("play"),
        Some(&super::color::TabColor::Teal)
    );

    ui.menu("repo-tab-1");
    ui.keys("end up enter");
    assert_eq!(ui.order(), "t0 t3");
    assert!(ui.state().group_colors.is_empty());
}

#[gpui::test]
fn closing_the_active_tab_shows_the_one_beside_it(cx: &mut TestAppContext) {
    let mut ui = open(tabs(3), cx);
    let mut state = ui.state();
    state.activate("t1");
    state.close(&["t1".into(), "t2".into()], None);
    assert_eq!(state.active_id().map(String::as_str), Some("t0"));
    state.close(&["t0".into()], None);
    assert!(state.tabs.is_empty() && state.active_id().is_none());
    // An order made for other tabs loses none.
    let mut state = tabs(3);
    for order in [vec!["t0"], vec!["t0", "t0", "t1"], vec!["t0", "t1", "gone"]] {
        let order: Vec<String> = order.into_iter().map(str::to_string).collect();
        assert!(!state.arrange(&order));
    }
    assert_eq!(state, tabs(3));
}

#[gpui::test]
fn a_drag_held_still_at_an_end_scrolls_to_the_last_tab(cx: &mut TestAppContext) {
    let mut ui = open(tabs(12), cx);
    let strip = ui.cx.debug_bounds("repo-tabs").expect("strip");
    let left = MouseButton::Left;
    ui.lift("repo-tab-0");
    let hold = |ui: &mut Harness, x: gpui::Pixels| {
        let at = point(x, strip.center().y);
        ui.cx.simulate_mouse_move(at, left, Modifiers::default());
        for _ in 0..400 {
            let frame = std::time::Duration::from_millis(17);
            ui.cx.executor().advance_clock(frame);
            ui.cx.run_until_parked();
        }
    };
    hold(&mut ui, strip.right() - px(8.));
    assert!(ui.is_shown("repo-tab-11"));
    hold(&mut ui, strip.left() + px(8.));
    assert!(ui.is_shown("repo-tab-0"));
    // Off the drag, the strip is left alone.
    ui.cx
        .simulate_mouse_up(strip.center(), left, Modifiers::default());
    ui.cx.simulate_mouse_move(
        point(strip.right() - px(8.), strip.center().y),
        None,
        Modifiers::default(),
    );
    ui.cx
        .executor()
        .advance_clock(std::time::Duration::from_secs(2));
    ui.cx.run_until_parked();
    assert!(ui.is_shown("repo-tab-0"));
}
