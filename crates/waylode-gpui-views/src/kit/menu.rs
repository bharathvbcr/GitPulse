// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! A floating menu: a context menu at the pointer, or a list under a button.
//!
//! The view keeps an `Option<Entity<Menu<T>>>`, draws it as its last child, and
//! listens: [`MenuEvent::Chose`] carries the value of the row, and
//! [`MenuEvent::Closed`] is the moment to drop it. Focus goes back to where it
//! was before the menu opened.

use gpui::{
    actions, anchored, deferred, div, prelude::*, px, App, Context, Entity, EventEmitter,
    FocusHandle, Focusable, MouseDownEvent, Pixels, Point, Role, ScrollHandle, SharedString,
    Subscription, Toggled, Window,
};

use super::icon::{icon, Icon};
use super::theme::{Theme, TEXT_BODY, TEXT_META, UI_FONT};

actions!(
    waylode_kit,
    [
        /// The next row that can be chosen.
        MenuNext,
        /// The previous row that can be chosen.
        MenuPrevious,
        /// The first row that can be chosen.
        MenuFirst,
        /// The last row that can be chosen.
        MenuLast,
        /// Chooses the row.
        MenuChoose,
        /// Closes the menu and chooses nothing.
        MenuClose
    ]
);

pub(super) fn bind_keys(cx: &mut App) {
    super::bind(
        cx,
        "KitMenu",
        vec![
            ("down", Box::new(MenuNext)),
            ("tab", Box::new(MenuNext)),
            ("up", Box::new(MenuPrevious)),
            ("shift-tab", Box::new(MenuPrevious)),
            ("home", Box::new(MenuFirst)),
            ("end", Box::new(MenuLast)),
            ("enter", Box::new(MenuChoose)),
            ("space", Box::new(MenuChoose)),
            ("escape", Box::new(MenuClose)),
        ],
    );
}

/// A row of a menu that gives back `T`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry<T> {
    pub label: SharedString,
    /// Smaller words at the end of the row: a shortcut, a count.
    pub hint: Option<SharedString>,
    pub icon: Option<Icon>,
    pub checked: Option<bool>,
    pub danger: bool,
    /// Starts a part of the menu.
    pub apart: bool,
    /// What choosing it gives, or why it cannot be chosen.
    pub value: Result<T, SharedString>,
}

impl<T> MenuEntry<T> {
    pub fn new(label: impl Into<SharedString>, value: T) -> Self {
        Self {
            label: label.into(),
            hint: None,
            icon: None,
            checked: None,
            danger: false,
            apart: false,
            value: Ok(value),
        }
    }

    /// A row that says why it cannot be used.
    pub fn unavailable(label: impl Into<SharedString>, why: impl Into<SharedString>) -> Self {
        let why = why.into();
        Self {
            label: label.into(),
            hint: None,
            icon: None,
            checked: None,
            danger: false,
            apart: false,
            value: Err(why),
        }
    }

    pub fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    pub fn hint(mut self, hint: impl Into<SharedString>) -> Self {
        self.hint = Some(hint.into());
        self
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }

    pub fn danger(mut self) -> Self {
        self.danger = true;
        self
    }

    pub fn apart(mut self) -> Self {
        self.apart = true;
        self
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuEvent<T> {
    Chose(T),
    Closed,
}

pub struct Menu<T> {
    label: SharedString,
    rows: Vec<MenuEntry<T>>,
    at: Point<Pixels>,
    row: usize,
    focus: FocusHandle,
    before: Option<FocusHandle>,
    scroll: ScrollHandle,
    closed: bool,
    _blur: Subscription,
}

impl<T: 'static> EventEmitter<MenuEvent<T>> for Menu<T> {}

impl<T: Clone + 'static> Menu<T> {
    /// Opens at a point of the window and takes the keyboard.
    pub fn open(
        label: impl Into<SharedString>,
        rows: Vec<MenuEntry<T>>,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let before = window.focused(cx);
        // A right click would go on to focus what is under the menu.
        window.prevent_default();
        let focus = cx.focus_handle();
        let blur = cx.on_focus_out(&focus, window, |this, _, _, cx| {
            // Focus went elsewhere by itself: do not take it back.
            this.before = None;
            this.finish(cx);
        });
        window.focus(&focus, cx);
        let checked = rows.iter().position(|row| row.checked == Some(true));
        let mut menu = Self {
            label: label.into(),
            rows,
            at,
            row: 0,
            focus,
            before,
            scroll: ScrollHandle::new(),
            closed: false,
            _blur: blur,
        };
        menu.row = checked.unwrap_or_else(|| menu.reach(0, 1));
        menu
    }

    /// The first row that can be chosen from `from` on, stepping by `by`.
    fn reach(&self, from: usize, by: usize) -> usize {
        let count = self.rows.len();
        (0..count)
            .map(|step| (from + step * by) % count)
            .find(|at| self.rows[*at].value.is_ok())
            .unwrap_or(0)
    }

    fn go(&mut self, row: usize, cx: &mut Context<Self>) {
        self.row = row;
        self.scroll.scroll_to_item(row);
        cx.notify();
    }

    fn finish(&mut self, cx: &mut Context<Self>) {
        if !std::mem::replace(&mut self.closed, true) {
            cx.emit(MenuEvent::Closed);
        }
    }

    fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(before) = self.before.take() {
            window.focus(&before, cx);
        }
        self.finish(cx);
    }

    fn choose(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Ok(value)) = self.rows.get(row).map(|row| row.value.clone()) else {
            return;
        };
        if let Some(before) = self.before.take() {
            window.focus(&before, cx);
        }
        cx.emit(MenuEvent::Chose(value));
        self.finish(cx);
    }
}

impl<T: 'static> Focusable for Menu<T> {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl<T: Clone + 'static> Render for Menu<T> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let count = self.rows.len().max(1);
        let has_icons = self.rows.iter().any(|row| row.icon.is_some());
        let drawn: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .map(|(at, row)| {
                let can = row.value.is_ok();
                let ink = if row.danger { theme.danger } else { theme.text };
                let name = match &row.value {
                    Ok(_) => row.label.clone(),
                    Err(why) => format!("{}, unavailable: {why}", row.label).into(),
                };
                let over = theme.hover;
                div()
                    .id(("kit-menu-row", at))
                    .debug_selector(move || format!("menu-row-{at}"))
                    .role(match row.checked {
                        Some(_) => Role::MenuItemCheckBox,
                        None => Role::MenuItem,
                    })
                    .aria_label(name)
                    .when_some(row.checked, |this, on| {
                        this.aria_toggled(if on { Toggled::True } else { Toggled::False })
                    })
                    .when(at == self.row && can, |this| {
                        this.aria_active_descendant().bg(theme.selection)
                    })
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(7.))
                    .px(px(8.))
                    .py(px(4.))
                    .rounded(px(5.))
                    .text_color(ink)
                    .when(row.apart && at > 0, |this| {
                        this.mt(px(4.)).border_t_1().border_color(theme.border)
                    })
                    .map(|this| {
                        if can {
                            this.cursor_pointer()
                                .hover(move |style| style.bg(over))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.choose(at, window, cx);
                                }))
                        } else {
                            this.opacity(0.5)
                        }
                    })
                    .when(has_icons, |this| {
                        this.child(match row.icon {
                            Some(shape) => icon(shape, px(13.), ink).into_any_element(),
                            None => div().size(px(13.)).flex_none().into_any_element(),
                        })
                    })
                    .child(div().flex_1().min_w_0().truncate().child(row.label.clone()))
                    .when_some(
                        row.value.as_ref().err().or(row.hint.as_ref()).cloned(),
                        |this, hint| {
                            this.child(
                                div()
                                    .max_w(px(180.))
                                    .truncate()
                                    .text_size(TEXT_META)
                                    .text_color(theme.muted)
                                    .child(hint),
                            )
                        },
                    )
                    .when(row.checked == Some(true), |this| {
                        this.child(icon(Icon::Check, px(12.), theme.accent))
                    })
            })
            .collect();
        let list = div()
            .id("kit-menu")
            .debug_selector(|| "menu".to_string())
            .key_context("KitMenu")
            .track_focus(&self.focus)
            .role(Role::Menu)
            .aria_label(self.label.clone())
            .on_action(cx.listener(move |this, _: &MenuNext, _, cx| {
                let next = this.reach((this.row + 1) % count, 1);
                this.go(next, cx);
            }))
            .on_action(cx.listener(move |this, _: &MenuPrevious, _, cx| {
                let back = count - 1;
                let next = this.reach((this.row + back) % count, back.max(1));
                this.go(next, cx);
            }))
            .on_action(cx.listener(|this, _: &MenuFirst, _, cx| {
                let next = this.reach(0, 1);
                this.go(next, cx);
            }))
            .on_action(cx.listener(move |this, _: &MenuLast, _, cx| {
                let next = this.reach(count - 1, (count - 1).max(1));
                this.go(next, cx);
            }))
            .on_action(cx.listener(|this, _: &MenuChoose, window, cx| {
                this.choose(this.row, window, cx);
            }))
            .on_action(cx.listener(|this, _: &MenuClose, window, cx| this.close(window, cx)))
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                this.close(window, cx);
            }))
            .occlude()
            .min_w(px(200.))
            .max_w(px(420.))
            .max_h(px(440.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .flex()
            .flex_col()
            .p(px(4.))
            .rounded(px(9.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .text_color(theme.text)
            .text_size(TEXT_BODY)
            .font_family(UI_FONT)
            .shadow_lg()
            .children(drawn);
        deferred(
            anchored()
                .position(self.at)
                .snap_to_window_with_margin(px(8.))
                .child(list),
        )
        .with_priority(2)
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
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<V>,
        field: fn(&mut V) -> &mut Self,
        chosen: fn(&mut V, T, &mut Window, &mut Context<V>),
    ) {
        let label = label.into();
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
