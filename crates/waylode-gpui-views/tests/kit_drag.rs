// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The bar between two panes, the slider and the choice from a list, worked by
//! pointer and by keyboard.

/// The test home, set up before `main`: the crate can link the app library,
/// whose stores would otherwise be the real profile.
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

use gpui::{div, prelude::*, px, App, Context, Entity, EventEmitter, FocusHandle, Focusable};
use gpui::{TestAppContext, Window};
use waylode_gpui_views::kit::drag::{on_split, splitter, Slider};
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::widgets::{select, surface};
use waylode_gpui_views::kit::{MenuEntry, OpenMenu, Theme};

struct Panes {
    focus: FocusHandle,
    width: f32,
    fruit: &'static str,
    slider: Entity<Slider>,
    menu: OpenMenu<&'static str>,
}

impl EventEmitter<()> for Panes {}

impl Focusable for Panes {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Panes {
    fn set(&mut self, width: f32, cx: &mut Context<Self>) {
        self.width = width.clamp(100., 400.);
        cx.notify();
    }
}

impl Render for Panes {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let (keys, pointer) = (cx.entity(), cx.entity());
        let holder = div().id("holder").flex().w_full().h(px(200.));
        surface("panes", "Panes", &theme)
            .track_focus(&self.focus)
            .child(
                on_split(holder, "bar", true, move |to, _, cx| {
                    pointer.update(cx, |this, cx| this.set(to, cx));
                })
                .child(div().w(px(self.width)).h_full())
                .child(splitter(
                    "bar",
                    "Resize list",
                    true,
                    self.width,
                    &theme,
                    move |to, _, cx| keys.update(cx, |this, cx| this.set(to, cx)),
                )),
            )
            .child(
                select("fruit", "Fruit", self.fruit, &theme).on_click(cx.listener(
                    |this, _, window, cx| {
                        let rows = ["Apple", "Pear"]
                            .map(|name| MenuEntry::new(name, name).checked(name == this.fruit));
                        let at = window.mouse_position();
                        this.menu.open(
                            ("Fruit", rows.to_vec()),
                            at,
                            window,
                            cx,
                            |this| &mut this.menu,
                            |this, fruit, _, _| this.fruit = fruit,
                        );
                    },
                )),
            )
            .child(self.slider.clone())
            .children(self.menu.draw())
    }
}

fn panes(cx: &mut TestAppContext) -> Ui<'_, Panes, ()> {
    open(
        |_| {},
        cx,
        |_, cx| Panes {
            focus: cx.focus_handle(),
            width: 200.,
            fruit: "Apple",
            slider: cx.new(|cx| Slider::new("level", "Level", 50., cx)),
            menu: OpenMenu::default(),
        },
    )
}

#[gpui::test]
fn a_bar_follows_the_pointer_and_the_arrow_keys(cx: &mut TestAppContext) {
    let mut ui = panes(cx);
    ui.drag("bar", 60., 0.);
    let width = ui.read(|view, _| view.width);
    assert!((width - 260.).abs() < 6., "{width}");
    // The press left the keyboard on the bar.
    ui.keys("right right left");
    assert_eq!(ui.read(|view, _| view.width), width + 16.);
    ui.drag("bar", 900., 0.);
    assert_eq!(ui.read(|view, _| view.width), 400., "the view keeps it in");
}

#[gpui::test]
fn a_choice_opens_on_the_chosen_row(cx: &mut TestAppContext) {
    let mut ui = panes(cx);
    ui.keys("tab tab enter down enter");
    assert_eq!(ui.read(|view, _| view.fruit), "Pear");
    assert!(!ui.has("menu"));
    ui.click("fruit");
    ui.keys("up enter");
    assert_eq!(ui.read(|view, _| view.fruit), "Apple");
}

#[gpui::test]
fn a_slider_is_pressed_and_stepped(cx: &mut TestAppContext) {
    let mut ui = panes(cx);
    ui.click("level");
    ui.keys("right pageup");
    assert_eq!(ui.read(|view, cx| view.slider.read(cx).value()), 61.);
    ui.keys("end right home");
    assert_eq!(ui.read(|view, cx| view.slider.read(cx).value()), 0.);
}
