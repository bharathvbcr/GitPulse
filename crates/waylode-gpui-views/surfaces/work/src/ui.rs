// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What the views here share: work in the background, a question before a
//! change, and small drawing.

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use gpui::{
    div, list, prelude::*, px, AnyElement, AnyView, App, ClickEvent, ClipboardItem, Context, Div,
    Entity, List, ListAlignment, ListState, Pixels, Point, Role, SharedString, Stateful,
    Subscription, Window,
};
use waylode_gpui_views::kit::menu::MenuEvent;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{button, caption, disabled_button, disclosure, tip, Tone};
use waylode_gpui_views::kit::{Dialog, DialogAnswer, DialogSpec, Menu, MenuEntry, Theme};

use crate::backend::WorkBackend;
use crate::text::with_unseen_shown;
use crate::wire::{AutoResolvedFile, PolicyStatus, PolicyVerdict};

/// Runs `work` off the main thread, then `then` in the view, if it still exists.
pub fn run<V: 'static, T: Send + 'static>(
    backend: &Arc<dyn WorkBackend>,
    window: &Window,
    cx: &mut Context<V>,
    work: impl FnOnce(&dyn WorkBackend) -> T + Send + 'static,
    then: impl FnOnce(&mut V, T, &mut Window, &mut Context<V>) + 'static,
) {
    let backend = backend.clone();
    cx.spawn_in(window, async move |this, cx| {
        let answer = cx
            .background_spawn(async move { work(backend.as_ref()) })
            .await;
        // An error here means that the view or its window is gone.
        let _ = this.update_in(cx, |view, window, cx| {
            then(view, answer, window, cx);
            cx.notify();
        });
    })
    .detach();
}

/// What a long job is at now. The job writes it, the view reads it.
#[derive(Clone, Default)]
pub struct Progress(Arc<Mutex<String>>);

impl Progress {
    pub fn set(&self, text: impl Into<String>) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = text.into();
    }

    pub fn text(&self) -> String {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Draws the view again now and then until the job lets go of its half.
    pub fn watch<V: 'static>(&self, cx: &mut Context<V>) {
        let job = Arc::downgrade(&self.0);
        cx.spawn(async move |this, cx| {
            while job.strong_count() > 1 {
                let wait = cx.background_executor().timer(Duration::from_millis(250));
                wait.await;
                if this.update(cx, |_, cx| cx.notify()).is_err() {
                    break;
                }
            }
        })
        .detach();
    }
}

/// A page of blocks with unlike heights, of which only those in sight are drawn.
pub struct Page(ListState);

impl Default for Page {
    fn default() -> Self {
        Self(ListState::new(0, ListAlignment::Top, px(400.)))
    }
}

impl Page {
    /// Draws `count` blocks. What is scrolled to stays when the count changes.
    pub fn draw<V: 'static>(
        &self,
        count: usize,
        cx: &mut Context<V>,
        block: impl Fn(&mut V, usize, &mut Window, &mut Context<V>) -> AnyElement + 'static,
    ) -> List {
        let had = self.0.item_count();
        if had != count {
            let same = had.min(count);
            self.0.splice(same..had, count - same);
        }
        let draw = cx.processor(move |view, at: usize, window, cx| block(view, at, window, cx));
        list(self.0.clone(), draw).flex_1().min_h_0().w_full()
    }

    pub fn show(&self, block: usize) {
        self.0.scroll_to_reveal_item(block);
    }

    pub fn to_top(&self) {
        self.show(0);
    }
}

/// What lies over a view: one question, one menu.
#[derive(Default)]
pub struct Asking {
    question: Option<(Entity<Dialog>, Subscription)>,
    menu: Option<(AnyView, Subscription)>,
}

impl Asking {
    pub fn is_open(&self) -> bool {
        self.question.is_some()
    }

    pub fn dialog(&self) -> Option<Entity<Dialog>> {
        self.question.as_ref().map(|(dialog, _)| dialog.clone())
    }

    pub fn menu(&self) -> Option<AnyView> {
        self.menu.as_ref().map(|(menu, _)| menu.clone())
    }
}

pub trait Asks: Sized + 'static {
    fn asking(&mut self) -> &mut Asking;
}

/// Opens a question and hands over its answer once. While one is open a second
/// is not asked: the person has to see what they answer.
pub fn ask<V: Asks>(
    view: &mut V,
    spec: DialogSpec,
    window: &mut Window,
    cx: &mut Context<V>,
    then: impl FnOnce(&mut V, DialogAnswer, &mut Window, &mut Context<V>) + 'static,
) {
    if view.asking().is_open() {
        return;
    }
    let dialog = cx.new(|cx| Dialog::open(spec, window, cx));
    let mut then = Some(then);
    let listen = cx.subscribe_in(&dialog, window, move |view, _, answer, window, cx| {
        view.asking().question = None;
        if let Some(then) = then.take() {
            then(view, answer.clone(), window, cx);
        }
        cx.notify();
    });
    view.asking().question = Some((dialog, listen));
    cx.notify();
}

/// Like [`ask`], and runs `then` only after a yes.
pub fn confirm<V: Asks>(
    view: &mut V,
    spec: DialogSpec,
    window: &mut Window,
    cx: &mut Context<V>,
    then: impl FnOnce(&mut V, &mut Window, &mut Context<V>) + 'static,
) {
    ask(view, spec, window, cx, |view, answer, window, cx| {
        if matches!(answer, DialogAnswer::Confirmed(_)) {
            then(view, window, cx);
        }
    });
}

/// Opens a menu at a point of the window and hands over the row that is chosen.
pub fn open_menu<V: Asks, T: Clone + 'static>(
    view: &mut V,
    label: &str,
    rows: Vec<MenuEntry<T>>,
    at: Point<Pixels>,
    window: &mut Window,
    cx: &mut Context<V>,
    then: impl Fn(&mut V, T, &mut Window, &mut Context<V>) + 'static,
) {
    let menu = cx.new(|cx| Menu::open(label.to_string(), rows, at, window, cx));
    let listen = cx.subscribe_in(&menu, window, move |view, _, event, window, cx| {
        match event {
            MenuEvent::Chose(value) => then(view, value.clone(), window, cx),
            MenuEvent::Closed => view.asking().menu = None,
        }
        cx.notify();
    });
    view.asking().menu = Some((menu.into(), listen));
    cx.notify();
}

/// A click handler in the view that, unlike `cx.listener`, does not hold on to
/// the context, so that a closure can return it.
pub fn on_press<V: 'static, F>(
    cx: &Context<V>,
    press: F,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static + use<V, F>
where
    F: Fn(&mut V, &ClickEvent, &mut Window, &mut Context<V>) + 'static,
{
    let view = cx.weak_entity();
    move |event, window, cx| {
        // An error here means that the view is gone.
        let _ = view.update(cx, |view, cx| press(view, event, window, cx));
    }
}

/// A button, or the same one unable to act with the reason.
pub fn button_if(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    tone: Tone,
    blocked: Option<&str>,
    theme: &Theme,
    press: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
) -> Stateful<Div> {
    match blocked {
        Some(why) => disabled_button(id, label, why.to_string(), theme),
        None => button(id, label, tone, theme).on_click(press),
    }
}

/// A wide control that holds more than words: a row, a banner. `label` is its
/// name and tooltip. The caller adds what it shows and the click handler.
pub fn press_area(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let (id, label) = (id.into(), label.into());
    let (over, accent) = (theme.hover, theme.accent);
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .role(Role::Button)
        .aria_label(label.clone())
        .focusable()
        .tab_stop(true)
        .flex()
        .items_center()
        .gap(px(7.))
        .min_w_0()
        .rounded(px(6.))
        .border_1()
        .border_color(gpui::transparent_black())
        .cursor_pointer()
        .hover(move |style| style.bg(over))
        .focus_visible(move |style| style.border_color(accent))
        .tooltip(tip(label))
}

/// What the policy says about a write that went through with a condition. The
/// plain "allowed" needs no words.
pub fn policy_note(verdict: &PolicyVerdict) -> Option<String> {
    let did = match verdict.status {
        PolicyStatus::Warned => "The policy warns",
        PolicyStatus::Demoted => "The policy was relaxed for this",
        PolicyStatus::Degraded => "The policy check was incomplete",
        _ => return None,
    };
    let why = [&verdict.reason, &verdict.detail, &verdict.rule];
    let why = why.into_iter().find(|text| !text.is_empty())?;
    Some(format!("{did}: {}", with_unseen_shown(why)))
}

/// Lines under each other, as a message with breaks needs them.
pub fn lines(text: &str) -> Div {
    div().flex().flex_col().children(text.lines().map(|line| {
        let line = if line.is_empty() { "\u{a0}" } else { line };
        div().child(SharedString::from(line.to_string()))
    }))
}

/// The head of the list of files settled by rule. The caller adds the handler
/// and, when open, [`settled_list`].
pub fn settled_head(
    id: impl Into<SharedString>,
    files: &[AutoResolvedFile],
    branch: Option<&str>,
    open: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let on = branch
        .map(|b| with_unseen_shown(&format!(" on {b}")))
        .unwrap_or_default();
    let label = format!("All files settled by rule{on} ({})", files.len());
    disclosure(id, label, open, theme)
}

pub fn settled_list(files: &[AutoResolvedFile], theme: &Theme) -> Div {
    div().flex().flex_col().pl(px(20.)).children(
        files
            .iter()
            .map(|file| caption(with_unseen_shown(&file.path), theme)),
    )
}

/// Lines of a patch, each in the colour of what it does.
pub fn patch_lines<'a>(lines: impl Iterator<Item = &'a str>, theme: &Theme) -> Div {
    let ink = |line: &str| {
        if line.starts_with("@@") {
            theme.info
        } else if line.starts_with('+') && !line.starts_with("+++") {
            theme.ok
        } else if line.starts_with('-') && !line.starts_with("---") {
            theme.danger
        } else {
            theme.muted
        }
    };
    let rows = lines.map(|line| {
        let text = if line.is_empty() { "\u{a0}" } else { line };
        // A huge minified line costs a layout of all of it, in sight or not.
        let text = crate::text::head(text, 2000);
        div()
            .text_color(ink(line))
            .child(SharedString::from(text.replace('\t', "    ")))
    });
    div()
        .flex()
        .flex_col()
        .font_family(CODE_FONT)
        .text_size(TEXT_META)
        .children(rows)
}

/// Lines drawn as one block of a [`Page`].
pub const PATCH_BLOCK: usize = 40;

pub fn copy(text: &str, cx: &mut App) {
    cx.write_to_clipboard(ClipboardItem::new_string(text.to_string()));
}
