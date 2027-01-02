// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The find field over a file, with go to line and, for an editor, replace.

use gpui::{
    div, prelude::*, px, App, Context, Entity, EventEmitter, FocusHandle, Focusable, Role, Window,
};
use waylode_gpui_views::kit::widgets::{
    button, caption, disabled_button, icon_button, toggle_chip, Tone,
};
use waylode_gpui_views::kit::{Icon, TextField, TextFieldEvent, Theme};

use crate::model::line_search::{match_label, SearchOptions, SearchResult};

#[derive(Clone, Copy, Debug, PartialEq, Eq, gpui::Action)]
#[action(namespace = waylode_files, no_json)]
pub enum FindKey {
    Previous,
    Close,
    ReplaceAll,
}

pub(super) fn bind_keys(cx: &mut App) {
    let keys: Vec<(&str, Box<dyn gpui::Action>)> = vec![
        ("escape", Box::new(FindKey::Close)),
        ("shift-enter", Box::new(FindKey::Previous)),
        ("secondary-enter", Box::new(FindKey::ReplaceAll)),
    ];
    waylode_gpui_views::kit::bind(cx, "FilesFind > TextField", keys);
    waylode_gpui_views::kit::bind(cx, "FilesFind", vec![("escape", Box::new(FindKey::Close))]);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindEvent {
    /// The words or the way to match them changed.
    Changed,
    Step {
        back: bool,
    },
    GoToLine(usize),
    Replace,
    ReplaceAll,
    Closed,
}

pub struct FindBar {
    id: &'static str,
    field: Entity<TextField>,
    line: Entity<TextField>,
    with: Option<Entity<TextField>>,
    options: SearchOptions,
    status: String,
    refused: bool,
    has_matches: bool,
    in_line_mode: bool,
    last_line: usize,
}

impl EventEmitter<FindEvent> for FindBar {}

impl Focusable for FindBar {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        if self.in_line_mode {
            self.line.focus_handle(cx)
        } else {
            self.field.focus_handle(cx)
        }
    }
}

impl FindBar {
    /// `id` starts every selector, such as `find-field` and `find-next`.
    pub fn new(
        id: &'static str,
        label: &'static str,
        replaces: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let field = cx.new(|cx| {
            TextField::new(format!("{id}-field"), label, cx).placeholder(format!("{label}…"))
        });
        cx.subscribe(&field, |_, _, event, cx| match event {
            TextFieldEvent::Changed => cx.emit(FindEvent::Changed),
            TextFieldEvent::Submitted => cx.emit(FindEvent::Step { back: false }),
            TextFieldEvent::Blurred => {}
        })
        .detach();
        let line = cx.new(|cx| {
            TextField::new(format!("{id}-line"), "Go to line", cx).placeholder("Go to line…")
        });
        cx.subscribe_in(&line, window, |this, line, event, _, cx| {
            if *event == TextFieldEvent::Submitted {
                let number = line.read(cx).text().trim().parse::<usize>().ok();
                match number.filter(|it| (1..=this.last_line.max(1)).contains(it)) {
                    Some(number) => cx.emit(FindEvent::GoToLine(number)),
                    None => {
                        this.status = format!("lines go from 1 to {}", this.last_line.max(1));
                        cx.notify();
                    }
                }
            }
        })
        .detach();
        let with = replaces.then(|| {
            let with = cx.new(|cx| {
                TextField::new(format!("{id}-with"), "Replace with", cx)
                    .placeholder("Replace with…")
            });
            cx.subscribe(&with, |_, _, event, cx| {
                if *event == TextFieldEvent::Submitted {
                    cx.emit(FindEvent::Replace);
                }
            })
            .detach();
            with
        });
        Self {
            id,
            field,
            line,
            with,
            options: SearchOptions::default(),
            status: String::new(),
            refused: false,
            has_matches: false,
            in_line_mode: false,
            last_line: 0,
        }
    }

    pub fn query(&self, cx: &App) -> String {
        self.field.read(cx).text()
    }

    pub fn replacement(&self, cx: &App) -> String {
        let with = self.with.as_ref();
        with.map(|it| it.read(cx).text()).unwrap_or_default()
    }

    pub fn options(&self) -> SearchOptions {
        self.options
    }

    /// Starts a search for `seed`, such as the selected words.
    pub fn open(&mut self, seed: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        self.in_line_mode = false;
        if let Some(seed) = seed.filter(|it| !it.is_empty() && !it.contains('\n')) {
            self.field.update(cx, |field, cx| field.set_text(seed, cx));
            cx.emit(FindEvent::Changed);
        }
        let focus = self.field.focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    pub fn open_line(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.in_line_mode = true;
        self.status.clear();
        let focus = self.line.focus_handle(cx);
        window.focus(&focus, cx);
        cx.notify();
    }

    /// Shows how a search went.
    pub fn show(
        &mut self,
        result: &SearchResult,
        current: usize,
        last_line: usize,
        cx: &mut Context<Self>,
    ) {
        self.last_line = last_line;
        self.refused = result.refused.is_some();
        self.has_matches = !result.matches.is_empty();
        if !self.in_line_mode {
            self.status = if self.field.read(cx).is_empty() {
                String::new()
            } else {
                match_label(result, current)
            };
        }
        cx.notify();
    }

    fn key(&mut self, key: &FindKey, _: &mut Window, cx: &mut Context<Self>) {
        cx.emit(match key {
            FindKey::Previous => FindEvent::Step { back: true },
            FindKey::Close => FindEvent::Closed,
            FindKey::ReplaceAll if self.with.is_some() && self.has_matches => FindEvent::ReplaceAll,
            FindKey::ReplaceAll => return,
        });
    }
}

impl Render for FindBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let id = self.id;
        let named = |name: &str| format!("{id}-{name}");
        let SearchOptions {
            case_sensitive,
            regex,
            whole_word,
            ..
        } = self.options;
        let option = |name: &str, label: &'static str, on: bool, set: fn(&mut SearchOptions)| {
            toggle_chip(named(name), label, on, &theme).on_click(cx.listener(
                move |this, _, _, cx| {
                    set(&mut this.options);
                    cx.emit(FindEvent::Changed);
                    cx.notify();
                },
            ))
        };
        let status = (!self.status.is_empty()).then(|| {
            div()
                .id(named("status"))
                .debug_selector(move || format!("{id}-status"))
                .role(Role::Status)
                .aria_label(self.status.clone())
                .child(
                    caption(self.status.clone(), &theme)
                        .when(self.refused, |this| this.text_color(theme.danger)),
                )
        });
        let step = |name: &str, shape, label: &'static str, back| {
            icon_button(named(name), shape, label, &theme)
                .when(!self.has_matches, |this| this.opacity(0.5))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(FindEvent::Step { back })))
        };
        let replaces = self.with.as_ref().filter(|_| !self.in_line_mode);
        let act = |name: &str, label: &'static str, event| {
            if self.has_matches {
                button(named(name), label, Tone::Neutral, &theme)
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(event)))
            } else {
                disabled_button(named(name), label, "nothing matches", &theme)
            }
        };
        div()
            .id(id)
            .key_context("FilesFind")
            .on_action(cx.listener(Self::key))
            .role(Role::Search)
            .aria_label("Find")
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(5.))
            .px(px(8.))
            .py(px(5.))
            .border_b_1()
            .border_color(theme.border)
            .map(|this| {
                if self.in_line_mode {
                    return this.child(div().w(px(180.)).child(self.line.clone()));
                }
                this.child(div().w(px(220.)).child(self.field.clone()))
                    .child(option("case", "Match case", case_sensitive, |it| {
                        it.case_sensitive = !it.case_sensitive;
                    }))
                    .child(option("word", "Whole word", whole_word, |it| {
                        it.whole_word = !it.whole_word;
                    }))
                    .child(option("regex", "Regex", regex, |it| it.regex = !it.regex))
                    .child(step("previous", Icon::ChevronUp, "Previous match", true))
                    .child(step("next", Icon::ChevronDown, "Next match", false))
            })
            .children(status)
            .when_some(replaces, |this, with| {
                this.child(div().w(px(180.)).child(with.clone()))
                    .child(act("replace", "Replace", FindEvent::Replace))
                    .child(act("replace-all", "Replace all", FindEvent::ReplaceAll))
            })
            .child(div().flex_1())
            .child(
                icon_button(named("close"), Icon::X, "Close find", &theme)
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(FindEvent::Closed))),
            )
    }
}
