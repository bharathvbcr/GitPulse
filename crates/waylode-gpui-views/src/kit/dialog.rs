// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Questions over a view: confirm, choose between two actions, or type a name.
//!
//! The view keeps an `Option<Entity<Dialog>>`, draws it as its last child and
//! listens for one [`DialogAnswer`]. Escape and the area around it cancel. The
//! button that destroys something is never the one Enter presses at first:
//! focus starts on Cancel there, as in the Svelte app.

use gpui::{
    actions, deferred, div, prelude::*, px, App, Context, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, MouseButton, Role, SharedString, Stateful, Subscription, Window,
};

use super::text_field::{TextField, TextFieldEvent};
use super::theme::{Theme, TEXT_BODY, TEXT_HEAD, UI_FONT};
use super::widgets::{button, FocusNext, FocusPrevious, Tone};

actions!(
    waylode_kit,
    [
        /// Closes the dialog without doing anything.
        Cancel
    ]
);

pub(super) fn bind_keys(cx: &mut App) {
    super::bind(
        cx,
        "KitDialog",
        vec![
            ("escape", Box::new(Cancel)),
            ("tab", Box::new(FocusNext)),
            ("shift-tab", Box::new(FocusPrevious)),
        ],
    );
}

type Check = Box<dyn Fn(&str) -> Option<String>>;

/// What to ask.
pub struct DialogSpec {
    title: SharedString,
    message: SharedString,
    confirm: SharedString,
    cancel: SharedString,
    alternate: Option<SharedString>,
    destructive: bool,
    text: Option<(SharedString, String, Option<Check>)>,
    placeholder: SharedString,
}

impl DialogSpec {
    /// Yes or no. Newlines in `message` are kept.
    pub fn confirm(
        title: impl Into<SharedString>,
        message: impl Into<SharedString>,
        confirm: impl Into<SharedString>,
    ) -> Self {
        Self {
            title: title.into(),
            message: message.into(),
            confirm: confirm.into(),
            cancel: "Cancel".into(),
            alternate: None,
            destructive: false,
            text: None,
            placeholder: SharedString::default(),
        }
    }

    /// A line of text. `label` names the field.
    pub fn text(
        title: impl Into<SharedString>,
        label: impl Into<SharedString>,
        initial: impl Into<String>,
        confirm: impl Into<SharedString>,
    ) -> Self {
        let mut spec = Self::confirm(title, "", confirm);
        spec.text = Some((label.into(), initial.into(), None));
        spec
    }

    pub fn message(mut self, message: impl Into<SharedString>) -> Self {
        self.message = message.into();
        self
    }

    pub fn destructive(mut self) -> Self {
        self.destructive = true;
        self
    }

    /// Other words for the answer that does nothing, such as "Keep editing".
    pub fn cancel_label(mut self, label: impl Into<SharedString>) -> Self {
        self.cancel = label.into();
        self
    }

    /// What an empty text field shows.
    pub fn placeholder(mut self, text: impl Into<SharedString>) -> Self {
        self.placeholder = text.into();
        self
    }

    /// A third answer, beside confirm and cancel.
    pub fn alternate(mut self, label: impl Into<SharedString>) -> Self {
        self.alternate = Some(label.into());
        self
    }

    /// Judges the text when it is given: words keep the dialog open and are
    /// shown under the field.
    pub fn validate(mut self, check: impl Fn(&str) -> Option<String> + 'static) -> Self {
        if let Some((_, _, slot)) = &mut self.text {
            *slot = Some(Box::new(check));
        }
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DialogAnswer {
    /// Confirmed, with the text when one was asked for.
    Confirmed(Option<String>),
    Alternate,
    Cancelled,
}

pub struct Dialog {
    spec: DialogSpec,
    focus: FocusHandle,
    cancel: FocusHandle,
    confirm: FocusHandle,
    field: Option<Entity<TextField>>,
    problem: Option<String>,
    before: Option<FocusHandle>,
    answered: bool,
    _field: Option<Subscription>,
}

impl EventEmitter<DialogAnswer> for Dialog {}

impl Dialog {
    pub fn open(spec: DialogSpec, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let before = window.focused(cx);
        let field = spec.text.as_ref().map(|(label, initial, _)| {
            cx.new(|cx| {
                TextField::new("dialog-field", label.clone(), cx)
                    .placeholder(spec.placeholder.clone())
                    .with_text(initial)
            })
        });
        let listen = field.as_ref().map(|field| {
            cx.subscribe_in(
                field,
                window,
                |this, _, event: &TextFieldEvent, window, cx| match event {
                    TextFieldEvent::Submitted => this.accept(window, cx),
                    TextFieldEvent::Changed => {
                        if this.problem.take().is_some() {
                            cx.notify();
                        }
                    }
                    TextFieldEvent::Blurred => {}
                },
            )
        });
        let (cancel, confirm) = (
            cx.focus_handle().tab_stop(true),
            cx.focus_handle().tab_stop(true),
        );
        let first = match &field {
            Some(field) => field.focus_handle(cx),
            None if spec.destructive => cancel.clone(),
            None => confirm.clone(),
        };
        window.focus(&first, cx);
        Self {
            spec,
            focus: cx.focus_handle(),
            cancel,
            confirm,
            field,
            problem: None,
            before,
            answered: false,
            _field: listen,
        }
    }

    /// Words from the host that refused the last answer. The dialog stays open.
    pub fn refuse(&mut self, problem: impl Into<String>, cx: &mut Context<Self>) {
        self.problem = Some(problem.into());
        self.answered = false;
        cx.notify();
    }

    /// [`Self::refuse`], and the keyboard goes back to what was being answered.
    pub fn refuse_in(
        &mut self,
        problem: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.refuse(problem, cx);
        let back = match &self.field {
            Some(field) => field.focus_handle(cx),
            None => self.cancel.clone(),
        };
        window.focus(&back, cx);
    }

    fn answer(&mut self, answer: DialogAnswer, window: &mut Window, cx: &mut Context<Self>) {
        if std::mem::replace(&mut self.answered, true) {
            return;
        }
        if let Some(before) = self.before.clone() {
            window.focus(&before, cx);
        }
        cx.emit(answer);
    }

    fn accept(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.field.as_ref().map(|field| field.read(cx).text());
        if let (Some(text), Some((_, _, Some(check)))) = (&text, &self.spec.text) {
            if let Some(problem) = check(text) {
                self.problem = Some(problem);
                cx.notify();
                return;
            }
        }
        self.answer(DialogAnswer::Confirmed(text), window, cx);
    }
}

impl Focusable for Dialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

/// The dimmed page and the box in the middle of it, for a dialog with its own
/// contents. Draw it with [`float`], and close it on [`Cancel`].
pub fn frame(
    id: &'static str,
    label: impl Into<SharedString>,
    width: gpui::Pixels,
    theme: &Theme,
) -> Stateful<gpui::Div> {
    div()
        .id(id)
        .debug_selector(move || id.to_string())
        .key_context("KitDialog")
        .role(Role::Dialog)
        .aria_label(label.into())
        .tab_group()
        .on_action(|_: &FocusNext, window: &mut Window, cx: &mut App| window.focus_next(cx))
        .on_action(|_: &FocusPrevious, window: &mut Window, cx: &mut App| window.focus_prev(cx))
        .occlude()
        .flex()
        .flex_col()
        .gap(px(12.))
        .w(width)
        .max_w(gpui::relative(0.92))
        .max_h(gpui::relative(0.88))
        .p(px(16.))
        .rounded(px(14.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.surface)
        .text_color(theme.text)
        .text_size(TEXT_BODY)
        .font_family(UI_FONT)
        .shadow_xl()
}

/// Puts a [`frame`] over the whole window. `outside` runs when the page around
/// it is pressed.
pub fn float(
    content: impl IntoElement,
    window: &Window,
    outside: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let room = window.viewport_size();
    deferred(
        gpui::anchored().position(gpui::Point::default()).child(
            div()
                .id("dialog-backdrop")
                .debug_selector(|| "dialog-backdrop".to_string())
                .occlude()
                .w(room.width)
                .h(room.height)
                .flex()
                .items_center()
                .justify_center()
                .bg(gpui::black().opacity(0.45))
                .on_mouse_down(MouseButton::Left, move |_, window, cx| outside(window, cx))
                .child(content),
        ),
    )
    .with_priority(1)
}

impl Render for Dialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let spec = &self.spec;
        let tone = if spec.destructive {
            Tone::Danger
        } else {
            Tone::Primary
        };
        let view = cx.entity();
        let lines = spec.message.lines().map(|line| {
            let line = if line.is_empty() { "\u{a0}" } else { line };
            div().child(SharedString::from(line.to_string()))
        });
        let content = frame("dialog", spec.title.clone(), px(440.), &theme)
            .aria_description(spec.message.clone())
            .when(spec.destructive, |this| this.role(Role::AlertDialog))
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &Cancel, window, cx| {
                this.answer(DialogAnswer::Cancelled, window, cx);
            }))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .text_size(TEXT_HEAD)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(spec.title.clone()),
            )
            .when(!spec.message.is_empty(), |this| {
                this.child(
                    div()
                        .id("dialog-message")
                        .min_h_0()
                        .max_h(px(260.))
                        .overflow_y_scroll()
                        .text_color(theme.muted)
                        .children(lines),
                )
            })
            .children(self.field.clone())
            .when_some(self.problem.clone(), |this, problem| {
                this.child(
                    div()
                        .id("dialog-problem")
                        .debug_selector(|| "dialog-problem".to_string())
                        .role(Role::Alert)
                        .aria_label(problem.clone())
                        .text_color(theme.danger)
                        .child(problem),
                )
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button("dialog-cancel", spec.cancel.clone(), Tone::Neutral, &theme)
                            .track_focus(&self.cancel)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.answer(DialogAnswer::Cancelled, window, cx);
                            })),
                    )
                    .when_some(spec.alternate.clone(), |this, label| {
                        this.child(
                            button("dialog-alternate", label, Tone::Danger, &theme).on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.answer(DialogAnswer::Alternate, window, cx);
                                }),
                            ),
                        )
                    })
                    .child(
                        button("dialog-confirm", spec.confirm.clone(), tone, &theme)
                            .track_focus(&self.confirm)
                            .on_click(cx.listener(|this, _, window, cx| this.accept(window, cx))),
                    ),
            );
        float(content, window, move |window, cx| {
            view.update(cx, |this, cx| {
                this.answer(DialogAnswer::Cancelled, window, cx);
            });
        })
    }
}
