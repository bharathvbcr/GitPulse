// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Making a tag at HEAD or at the tip of a branch.

use gpui::{
    div, prelude::*, px, App, Context, Entity, EventEmitter, FocusHandle, Focusable, MouseButton,
    Subscription, Window,
};
use waylode_gpui_views::kit::dialog::{float, frame, Cancel};
use waylode_gpui_views::kit::format::short_hash;
use waylode_gpui_views::kit::widgets::{button, caption, checkbox, icon_button, Tone};
use waylode_gpui_views::kit::{Icon, TextField, TextFieldEvent, Theme};

use super::hands::Hands;
use super::merge::Closed;
use super::parts::{dialog_head, disabled_button};
use crate::wire::TagRequest;

pub struct TagDialog {
    hands: Hands,
    path: String,
    /// The branch and commit to tag; `None` is HEAD.
    at: Option<(String, String)>,
    name: Entity<TextField>,
    message: Entity<TextField>,
    key: Entity<TextField>,
    sign: bool,
    busy: bool,
    focus: FocusHandle,
    _watch: Vec<Subscription>,
}

impl EventEmitter<Closed> for TagDialog {}

impl Focusable for TagDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

const OPTIONAL: &str = "Tag message (optional, creates annotated tag)";
const REQUIRED: &str = "Tag message (required for signed tags)";

impl TagDialog {
    pub fn new(
        hands: Hands,
        at: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = cx.new(|cx| TextField::new("tag-name", "Tag name", cx).placeholder("v1.0.0"));
        let message =
            cx.new(|cx| TextField::new("tag-message", "Tag message", cx).placeholder(OPTIONAL));
        let key = cx.new(|cx| {
            TextField::new("tag-key", "Signing key", cx)
                .placeholder("Signing key ID or path (optional)")
        });
        window.focus(&name.focus_handle(cx), cx);
        let watch =
            [&name, &message, &key]
                .map(|field| {
                    cx.subscribe_in(field, window, |this: &mut Self, _, event, window, cx| {
                        match event {
                            TextFieldEvent::Submitted => this.submit(window, cx),
                            _ => cx.notify(),
                        }
                    })
                })
                .into();
        let path = hands.repo.read(cx).path().unwrap_or_default().to_string();
        Self {
            hands,
            path,
            at,
            name,
            message,
            key,
            sign: false,
            busy: false,
            focus: cx.focus_handle(),
            _watch: watch,
        }
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        if !self.busy {
            cx.emit(Closed);
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = |field: &Entity<TextField>| {
            Some(field.read(cx).text().trim().to_string()).filter(|text| !text.is_empty())
        };
        let Some(tag_name) = text(&self.name).filter(|_| !self.busy) else {
            return;
        };
        let signed = || self.sign.then(|| format!("Tag {tag_name}"));
        let request = TagRequest {
            commit_id: self.at.as_ref().map(|(_, commit)| commit.clone()),
            message: text(&self.message).or_else(signed),
            sign: self.sign.then_some(true),
            signing_key: text(&self.key).filter(|_| self.sign),
            tag_name,
        };
        self.busy = true;
        cx.notify();
        let (view, path) = (cx.entity(), self.path.clone());
        self.hands.run(window, cx, async move |hands, cx| {
            let done = hands.create_tag(&path, request, cx).await;
            view.update(cx, |this, cx| {
                this.busy = false;
                if done {
                    cx.emit(Closed);
                }
                cx.notify();
            });
        });
    }
}

impl Render for TagDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let (title, about) = match &self.at {
            Some((name, commit)) => (
                format!("Create tag at {name}"),
                format!("Tag pointing at {}:", short_hash(commit)),
            ),
            None => (
                "Create tag at HEAD".to_string(),
                "Tag for the current HEAD:".to_string(),
            ),
        };
        let close = icon_button("tag-close", Icon::X, "Close", &theme)
            .on_click(cx.listener(|this, _, _, cx| this.close(cx)));
        let go = if self.busy {
            disabled_button("tag-submit", "Creating…", "It is running.", &theme)
        } else if self.name.read(cx).text().trim().is_empty() {
            disabled_button(
                "tag-submit",
                "Create tag",
                "Enter a tag name first.",
                &theme,
            )
        } else {
            button("tag-submit", "Create tag", Tone::Primary, &theme)
                .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx)))
        };
        let view = cx.entity();
        let content = frame("tag-dialog", title.clone(), px(420.), &theme)
            .track_focus(&self.focus)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &Cancel, _, cx| this.close(cx)))
            .child(dialog_head(title, close))
            .child(caption(about, &theme))
            .child(self.name.clone())
            .child(self.message.clone())
            .child(
                checkbox("tag-sign", "Sign tag", Some(self.sign), &theme).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.sign = !this.sign;
                        let hint = if this.sign { REQUIRED } else { OPTIONAL };
                        this.message
                            .update(cx, |field, cx| field.set_placeholder(hint, cx));
                        cx.notify();
                    },
                )),
            )
            .child(caption(
                "Sign this tag with Git's configured GPG or SSH key.",
                &theme,
            ))
            .children(self.sign.then(|| self.key.clone()))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        button("tag-cancel", "Cancel", Tone::Neutral, &theme)
                            .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                    )
                    .child(go),
            );
        float(content, window, move |_, cx| {
            view.update(cx, |this, cx| this.close(cx));
        })
    }
}
