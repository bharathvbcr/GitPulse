// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Messages over the window, ported from `src/lib/stores/toastStore.ts`.
//!
//! An error stays until it is dismissed: what it says is something the person
//! may have to act on. The stack keeps five, and an error is the last to go.

use std::time::Duration;

use gpui::{deferred, div, prelude::*, px, Context, Hsla, Role, Task, Window};

use super::event::{ToastKind, ToastRequest};
use super::icon::{icon, Icon};
use super::theme::{Theme, TEXT_BODY, UI_FONT};
use super::widgets::icon_button;

pub const MAX_TOASTS: usize = 5;

/// How long a message stays. `None` is until it is dismissed.
pub fn lifetime(kind: ToastKind) -> Option<Duration> {
    match kind {
        ToastKind::Success => Some(Duration::from_millis(3_500)),
        ToastKind::Info => Some(Duration::from_millis(4_000)),
        ToastKind::Warning => Some(Duration::from_millis(6_000)),
        ToastKind::Error => None,
    }
}

struct Toast {
    id: u64,
    request: ToastRequest,
    _clock: Option<Task<()>>,
}

#[derive(Default)]
pub struct ToastStack {
    toasts: Vec<Toast>,
    last: u64,
    /// The pointer is over the stack: nothing leaves while it is read.
    held: bool,
}

impl ToastStack {
    pub fn push(&mut self, request: ToastRequest, cx: &mut Context<Self>) {
        self.last += 1;
        let id = self.last;
        let clock = lifetime(request.kind).map(|life| self.clock(id, life, cx));
        self.toasts.push(Toast {
            id,
            request,
            _clock: clock,
        });
        if self.toasts.len() > MAX_TOASTS {
            let is_error = |toast: &Toast| toast.request.kind == ToastKind::Error;
            let out = self.toasts.iter().position(|toast| !is_error(toast));
            self.toasts.remove(out.unwrap_or(0));
        }
        cx.notify();
    }

    fn clock(&self, id: u64, life: Duration, cx: &mut Context<Self>) -> Task<()> {
        cx.spawn(async move |this, cx| loop {
            cx.background_executor().timer(life).await;
            let done = this.update(cx, |this, cx| {
                if !this.held {
                    this.dismiss(id, cx);
                }
                !this.held
            });
            if done.unwrap_or(true) {
                return;
            }
        })
    }

    pub fn dismiss(&mut self, id: u64, cx: &mut Context<Self>) {
        self.toasts.retain(|toast| toast.id != id);
        cx.notify();
    }

    pub fn messages(&self) -> Vec<&str> {
        let all = self.toasts.iter();
        all.map(|toast| toast.request.message.as_str()).collect()
    }
}

impl Render for ToastStack {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let look = |kind: ToastKind| -> (Icon, Hsla) {
            match kind {
                ToastKind::Success => (Icon::CheckCircle2, theme.ok),
                ToastKind::Info => (Icon::Info, theme.info),
                ToastKind::Warning => (Icon::AlertTriangle, theme.warn),
                ToastKind::Error => (Icon::AlertCircle, theme.danger),
            }
        };
        let drawn: Vec<_> = self
            .toasts
            .iter()
            .map(|toast| {
                let (shape, ink) = look(toast.request.kind);
                let id = toast.id;
                div()
                    .id(("toast", id))
                    .debug_selector(move || format!("toast-{id}"))
                    .role(if toast.request.kind == ToastKind::Error {
                        Role::Alert
                    } else {
                        Role::Status
                    })
                    .aria_label(toast.request.message.clone())
                    .occlude()
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .w(px(360.))
                    .p(px(10.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(ink.opacity(0.5))
                    .bg(theme.surface)
                    .shadow_lg()
                    .child(icon(shape, px(15.), ink))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .line_clamp(8)
                            .child(toast.request.message.clone()),
                    )
                    .child(
                        icon_button(format!("toast-close-{id}"), Icon::X, "Dismiss", &theme)
                            .on_click(cx.listener(move |this, _, _, cx| this.dismiss(id, cx))),
                    )
            })
            .collect();
        deferred(
            div()
                .id("toasts")
                .absolute()
                .right(px(16.))
                .bottom(px(36.))
                .flex()
                .flex_col()
                .gap(px(8.))
                .text_size(TEXT_BODY)
                .text_color(theme.text)
                .font_family(UI_FONT)
                .on_hover(cx.listener(|this, over: &bool, _, _| this.held = *over))
                .children(drawn),
        )
        .with_priority(3)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[gpui::test]
    fn only_an_error_stays(cx: &mut TestAppContext) {
        let stack = cx.new(|_| ToastStack::default());
        let push = |kind, message: &str, cx: &mut TestAppContext| {
            let message = message.to_string();
            stack.update(cx, |stack, cx| {
                stack.push(ToastRequest { kind, message }, cx);
            });
        };
        push(ToastKind::Error, "failed", cx);
        for at in 0..MAX_TOASTS {
            push(ToastKind::Success, &format!("done {at}"), cx);
        }
        stack.read_with(cx, |stack, _| {
            assert_eq!(stack.toasts.len(), MAX_TOASTS);
            assert_eq!(stack.messages()[0], "failed", "an error is the last to go");
        });
        cx.executor().advance_clock(Duration::from_secs(10));
        cx.run_until_parked();
        stack.read_with(cx, |stack, _| assert_eq!(stack.messages(), ["failed"]));
    }
}
