// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The shared widgets, used as a view uses them.

/// The test home, set up before `main`: the crate can link the app library,
/// whose stores would otherwise be the real profile.
#[path = "../../../src-tauri/src/test_support/env.rs"]
mod hermetic_env;

use gpui::{
    div, prelude::*, App, Context, Entity, EventEmitter, FocusHandle, Focusable, Modifiers,
    TestAppContext, Window,
};
use waylode_gpui_views::kit::menu::MenuEvent;
use waylode_gpui_views::kit::testing::{open, Ui};
use waylode_gpui_views::kit::widgets::{
    button, chip, disabled_button, empty, failure, icon_button, loading, meter, notice, segment,
    segments, spinner, stacked_bar, surface, switch, toolbar, Tone,
};
use waylode_gpui_views::kit::{
    chart, markdown, Dialog, DialogAnswer, DialogSpec, Icon, Menu, MenuEntry, TextField,
    TextFieldEvent, Theme,
};

#[derive(Clone, Debug, PartialEq)]
enum Seen {
    Pressed,
    Submitted(String),
    Chose(u8),
    Answer(DialogAnswer),
}

struct Gallery {
    focus: FocusHandle,
    name: Entity<TextField>,
    notes: Entity<TextField>,
    menu: Option<Entity<Menu<u8>>>,
    dialog: Option<Entity<Dialog>>,
    on: bool,
}

impl EventEmitter<Seen> for Gallery {}

impl Focusable for Gallery {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Gallery {
    fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let name = cx.new(|cx| TextField::new("name", "Name", cx).placeholder("A name"));
        let notes = cx.new(|cx| TextField::new("notes", "Notes", cx).multiline(2, 6));
        for field in [&name, &notes] {
            cx.subscribe_in(field, window, |_, field, event, _, cx| {
                if *event == TextFieldEvent::Submitted {
                    let text = field.read(cx).text();
                    cx.emit(Seen::Submitted(text));
                }
            })
            .detach();
        }
        Self {
            focus: cx.focus_handle(),
            name,
            notes,
            menu: None,
            dialog: None,
            on: false,
        }
    }

    fn open_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rows = vec![
            MenuEntry::unavailable("Push", "there is no remote"),
            MenuEntry::new("Fetch", 1).icon(Icon::Download).hint("F5"),
            MenuEntry::new("Delete", 2).danger().apart(),
        ];
        let at = window.mouse_position();
        let menu = cx.new(|cx| Menu::open("Actions", rows, at, window, cx));
        cx.subscribe(&menu, |this, _, event, cx| match event {
            MenuEvent::Chose(value) => cx.emit(Seen::Chose(*value)),
            MenuEvent::Closed => {
                this.menu = None;
                cx.notify();
            }
        })
        .detach();
        self.menu = Some(menu);
        cx.notify();
    }

    fn ask(&mut self, spec: DialogSpec, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.new(|cx| Dialog::open(spec, window, cx));
        cx.subscribe(&dialog, |this, _, answer: &DialogAnswer, cx| {
            this.dialog = None;
            cx.emit(Seen::Answer(answer.clone()));
            cx.notify();
        })
        .detach();
        self.dialog = Some(dialog);
        cx.notify();
    }
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let (blocks, _) = markdown::parse("# Hi\n\n- [x] *a* [b](https://c.d) `e`\n\n> q\n\n---");
        surface("gallery", "Gallery", &theme)
            .track_focus(&self.focus)
            .child(
                toolbar(&theme)
                    .child(
                        segments("tabs", "Lists", &theme)
                            .child(segment("tab-a", "A", true, &theme))
                            .child(segment("tab-b", "B", false, &theme)),
                    )
                    .child(
                        button("go", "Go", Tone::Primary, &theme)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(Seen::Pressed))),
                    )
                    .child(disabled_button("no", "No", "nothing to do", &theme))
                    .child(
                        icon_button("more", Icon::MoreHorizontal, "More", &theme).on_click(
                            cx.listener(|this, _, window, cx| {
                                this.open_menu(window, cx);
                            }),
                        ),
                    )
                    .child(switch("on", "On", self.on, &theme).on_click(cx.listener(
                        |this, _, _, cx| {
                            this.on = !this.on;
                            cx.notify();
                        },
                    )))
                    .child(chip("3", Tone::Warn, &theme))
                    .child(spinner("busy", gpui::px(12.), &theme, cx)),
            )
            .child(self.name.clone())
            .child(self.notes.clone())
            .child(notice("note", "Something", Tone::Info, &theme))
            .child(failure(
                "failed",
                "Could not read",
                "denied.",
                button("retry", "Try again", Tone::Neutral, &theme),
                &theme,
            ))
            .child(meter("used", "Used", f32::NAN, Tone::Ok, &theme))
            .child(stacked_bar(
                vec![(1., theme.ok), (0., theme.warn)],
                gpui::px(4.),
            ))
            .child(chart::bars(
                "bars",
                "Two days",
                vec![Some(1.), None],
                theme.accent,
                theme.border,
                gpui::px(20.),
            ))
            .child(chart::sparkline(
                "line",
                "Three days",
                vec![Some(1.), None, Some(2.), Some(3.)],
                theme.accent,
                gpui::px(20.),
            ))
            .child(div().child(markdown::render("md", &blocks, &theme, |_, _, _| {})))
            .child(empty("none", "Nothing", "There is nothing.", &theme))
            .child(loading("wait", "Reading", &theme, cx))
            .children(self.menu.clone())
            .children(self.dialog.clone())
    }
}

fn gallery(cx: &mut TestAppContext) -> Ui<'_, Gallery, Seen> {
    open(|_| {}, cx, Gallery::new)
}

#[gpui::test]
fn every_part_is_drawn_and_the_keyboard_presses_buttons(cx: &mut TestAppContext) {
    let mut ui = gallery(cx);
    for part in [
        "go", "no", "more", "on", "name", "notes", "note", "failed", "none", "wait",
    ] {
        assert!(ui.has(part), "{part}");
    }
    // A segment, the other one, then the button.
    ui.keys("tab tab tab enter");
    assert_eq!(ui.last_event(), Some(Seen::Pressed));
    ui.click("on");
    assert!(ui.read(|view, _| view.on));
}

#[gpui::test]
fn a_line_is_typed_edited_and_submitted(cx: &mut TestAppContext) {
    let mut ui = gallery(cx);
    ui.click("name");
    ui.type_text("main branch");
    ui.keys("ctrl-backspace backspace enter");
    assert_eq!(ui.last_event(), Some(Seen::Submitted("main".into())));
    ui.keys("secondary-z secondary-a secondary-c end secondary-v enter");
    let Some(Seen::Submitted(text)) = ui.last_event() else {
        panic!("submitted");
    };
    assert!(text.len() > "main".len() && !text.contains('\n'), "{text}");
}

#[gpui::test]
fn a_wrapping_field_keeps_its_lines(cx: &mut TestAppContext) {
    let mut ui = gallery(cx);
    ui.click("notes");
    ui.type_text("one");
    ui.keys("enter");
    ui.type_text("two");
    ui.keys("up end");
    ui.type_text("!");
    ui.keys("secondary-enter");
    assert_eq!(ui.last_event(), Some(Seen::Submitted("one!\ntwo".into())));
}

#[gpui::test]
fn a_menu_skips_what_cannot_be_chosen_and_gives_focus_back(cx: &mut TestAppContext) {
    let mut ui = gallery(cx);
    ui.click("more");
    assert!(ui.has("menu-row-0"));
    ui.click("menu-row-0");
    assert!(ui.has("menu"), "an unavailable row does nothing");
    ui.keys("down enter");
    assert_eq!(ui.last_event(), Some(Seen::Chose(2)));
    assert!(!ui.has("menu"));
    // Focus is back on the button, which opens it again.
    ui.keys("enter");
    assert!(ui.has("menu"));
    ui.keys("up up enter");
    assert_eq!(ui.last_event(), Some(Seen::Chose(1)));
    ui.keys("enter escape");
    assert!(!ui.has("menu"));
}

#[gpui::test]
fn enter_does_not_destroy_and_escape_cancels(cx: &mut TestAppContext) {
    let mut ui = gallery(cx);
    let spec = || DialogSpec::confirm("Delete?", "It goes.\n\nFor good.", "Delete").destructive();
    ui.update(|view, window, cx| view.ask(spec(), window, cx));
    ui.keys("enter");
    assert_eq!(ui.last_event(), Some(Seen::Answer(DialogAnswer::Cancelled)));
    ui.update(|view, window, cx| view.ask(spec(), window, cx));
    ui.click("dialog-confirm");
    let yes = Seen::Answer(DialogAnswer::Confirmed(None));
    assert_eq!(ui.last_event(), Some(yes));
    ui.update(|view, window, cx| view.ask(spec(), window, cx));
    ui.keys("escape");
    assert_eq!(ui.last_event(), Some(Seen::Answer(DialogAnswer::Cancelled)));
    assert!(!ui.has("dialog"));
    ui.update(|view, window, cx| view.ask(spec(), window, cx));
    let corner = gpui::point(gpui::px(5.), gpui::px(5.));
    ui.cx.simulate_click(corner, Modifiers::default());
    ui.settle();
    assert!(!ui.has("dialog"), "a press outside cancels");
}

#[gpui::test]
fn a_refused_name_keeps_the_dialog_open(cx: &mut TestAppContext) {
    let mut ui = gallery(cx);
    let spec = DialogSpec::text("New branch", "Name", "a b", "Create").validate(|text| {
        text.contains(' ')
            .then(|| "A name has no spaces".to_string())
    });
    ui.update(|view, window, cx| view.ask(spec, window, cx));
    ui.keys("enter");
    assert!(ui.has("dialog-problem") && ui.events().is_empty());
    ui.keys("secondary-a");
    ui.type_text("ab");
    assert!(!ui.has("dialog-problem"));
    ui.keys("enter");
    let named = DialogAnswer::Confirmed(Some("ab".into()));
    assert_eq!(ui.last_event(), Some(Seen::Answer(named)));
}
