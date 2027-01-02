// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Pieces that more than one of these views draws.

use std::time::Duration;

use gpui::{
    div, prelude::*, px, AnyElement, App, Context, Div, Entity, Point, SharedString, Stateful,
    Subscription, Task, Window,
};
use waylode_gpui_views::kit::menu::MenuEvent;
use waylode_gpui_views::kit::theme::{TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{self, button, caption, notice, stacked_bar, Tone};
use waylode_gpui_views::kit::{icon, Icon, Menu, MenuEntry, Theme, ToastKind};

use super::hands::Hands;
use crate::model::text::failure;

/// A list that took this long is probably waiting for a hook.
const HOOK_AFTER: Duration = Duration::from_secs(4);

#[derive(PartialEq)]
enum Stop {
    Waiting,
    Offered,
    Stopping,
    NothingRuns,
}

/// Says that a hook may be what takes the time, once something has run for a
/// few seconds. Make one when it starts and drop it when it ends.
pub struct HookNotice {
    hands: Hands,
    stop: Stop,
    _timer: Task<()>,
}

impl HookNotice {
    pub fn new(hands: Hands, cx: &mut Context<Self>) -> Self {
        let timer = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOOK_AFTER).await;
            // An error here means that the work is over.
            let _ = this.update(cx, |this, cx| {
                this.stop = Stop::Offered;
                cx.notify();
            });
        });
        Self {
            hands,
            stop: Stop::Waiting,
            _timer: timer,
        }
    }

    fn stop(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.stop = Stop::Stopping;
        cx.notify();
        let hands = self.hands.clone();
        cx.spawn_in(window, async move |this, cx| {
            let stopped = hands
                .repo
                .update(cx, |repo, cx| repo.ask(|b, r| b.cancel_hooks(r, false), cx))
                .await;
            if let Err(why) = &stopped {
                let text = failure("stop", "the hook", why);
                hands.say(ToastKind::Error, text, cx);
            }
            // An error here means that the work is over.
            let _ = this.update(cx, |this, cx| {
                this.stop = match stopped {
                    Ok(0) => Stop::NothingRuns,
                    Ok(_) => Stop::Stopping,
                    Err(_) => Stop::Offered,
                };
                cx.notify();
            });
        })
        .detach();
    }
}

impl Render for HookNotice {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let text = match self.stop {
            Stop::Waiting => return div(),
            Stop::Offered => "Still running. A repository hook (pre-commit, commit-msg, …) may be what is taking the time.",
            Stop::Stopping => "Stopping…",
            Stop::NothingRuns => "Nothing is running a hook right now.",
        };
        div().child(notice("hook-notice", text, Tone::Info, &theme).when(
            self.stop == Stop::Offered,
            |this| {
                this.child(
                    button("hook-stop", "Stop", Tone::Neutral, &theme)
                        .on_click(cx.listener(|this, _, window, cx| this.stop(window, cx))),
                )
            },
        ))
    }
}

/// A menu that is open, if one is.
pub struct OpenMenu<T: Clone + 'static> {
    menu: Option<(Entity<Menu<T>>, Subscription)>,
}

impl<T: Clone + 'static> Default for OpenMenu<T> {
    fn default() -> Self {
        Self { menu: None }
    }
}

impl<T: Clone + 'static> OpenMenu<T> {
    /// Opens a menu of `V`, which hears what was chosen from it. `field` finds
    /// this menu in `V`.
    pub fn open<V: 'static>(
        &mut self,
        (label, entries): (impl Into<SharedString>, Vec<MenuEntry<T>>),
        at: Point<gpui::Pixels>,
        window: &mut Window,
        cx: &mut Context<V>,
        field: fn(&mut V) -> &mut Self,
        chosen: fn(&mut V, T, &mut Window, &mut Context<V>),
    ) {
        let label = label.into();
        // A right click would go on to focus what is under the menu.
        window.prevent_default();
        let menu = cx.new(|cx| Menu::open(label, entries, at, window, cx));
        let listen = cx.subscribe_in(&menu, window, move |this, menu, event, window, cx| {
            let open = field(this);
            // A menu that was replaced closes after the new one opened.
            if open.menu.as_ref().is_some_and(|(open, _)| open == menu) {
                open.menu = None;
            }
            cx.notify();
            if let MenuEvent::Chose(value) = event {
                chosen(this, value.clone(), window, cx);
            }
        });
        self.menu = Some((menu, listen));
        cx.notify();
    }

    pub fn close(&mut self) {
        self.menu = None;
    }

    pub fn draw(&self) -> Option<Entity<Menu<T>>> {
        self.menu.as_ref().map(|(menu, _)| menu.clone())
    }
}

/// `+12 −3` with a small bar of the same two parts.
pub fn churn(added: usize, removed: usize, theme: &Theme) -> Option<Div> {
    (added > 0 || removed > 0).then(|| {
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(3.))
            .text_size(TEXT_MICRO)
            .children((added > 0).then(|| ink(format!("+{added}"), theme.ok)))
            .children((removed > 0).then(|| ink(format!("−{removed}"), theme.danger)))
            .child(
                div()
                    .w(px(22.))
                    .rounded_full()
                    .overflow_hidden()
                    .child(stacked_bar(
                        vec![(added as f32, theme.ok), (removed as f32, theme.danger)],
                        px(3.),
                    )),
            )
    })
}

pub fn ink(text: impl Into<SharedString>, color: gpui::Hsla) -> Div {
    div().flex_none().text_color(color).child(text.into())
}

/// A word of state beside a name.
pub fn badge(text: impl Into<SharedString>, color: gpui::Hsla, theme: &Theme) -> Div {
    div()
        .flex_none()
        .px(px(5.))
        .rounded_full()
        .text_size(TEXT_MICRO)
        .bg(theme.tint(color))
        .text_color(color)
        .child(text.into())
}

/// A line of small text with an icon before it.
pub fn remark(shape: Icon, text: impl Into<SharedString>, tone: Tone, theme: &Theme) -> Div {
    let color = tone.ink(theme);
    div()
        .flex()
        .flex_none()
        .gap(px(6.))
        .text_size(TEXT_META)
        .text_color(color)
        .child(icon(shape, px(12.), color))
        .child(div().flex_1().min_w_0().child(text.into()))
}

/// A field with its name above it.
pub fn labelled(name: impl Into<SharedString>, field: impl IntoElement, theme: &Theme) -> Div {
    div()
        .flex()
        .flex_col()
        .gap(px(3.))
        .min_w_0()
        .child(caption(name, theme))
        .child(field)
}

/// The head of a dialog: what it is and a button that closes it.
pub fn dialog_head(title: impl Into<SharedString>, close: impl IntoElement) -> AnyElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_between()
        .gap(px(8.))
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_size(waylode_gpui_views::kit::theme::TEXT_TITLE)
                .font_weight(gpui::FontWeight::SEMIBOLD)
                .child(title.into()),
        )
        .child(close)
        .into_any_element()
}

/// The kit's, but the keyboard stays on it: most of these can be pressed again
/// in a moment.
pub fn disabled_button(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    why: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    widgets::disabled_button(id, label, why, theme).focusable()
}

/// What a fetch, pull or push is doing, with a button that stops it.
pub fn cancel_pill(hands: &Hands, theme: &Theme, cx: &App) -> Option<AnyElement> {
    let label = hands.repo.read(cx).remote_label()?;
    let hands = hands.clone();
    Some(
        notice("remote-running", label, Tone::Info, theme)
            .child(
                button("remote-stop", "Stop", Tone::Neutral, theme).on_click(
                    move |_, window, cx| {
                        hands.run(window, cx, async move |hands, cx| {
                            hands.stop_remote(cx).await;
                        });
                    },
                ),
            )
            .into_any_element(),
    )
}
