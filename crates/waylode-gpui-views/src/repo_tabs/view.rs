// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Draws the repository strip and the menu of what does not fit on it.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use gpui::{
    anchored, deferred, div, img, point, prelude::*, px, rgb, Anchor, AnyElement, App, Bounds,
    ClickEvent, Context, Div, DragMoveEvent, EventEmitter, FocusHandle, Focusable, FontWeight,
    Image, MouseButton, MouseDownEvent, Pixels, Role, ScrollHandle, SharedString, Stateful, Task,
    Window,
};

use super::arrange::RepoTabsEvent;
use super::color::{initials, TabColor};
use super::menu::TabMenu;
use super::model::{GroupHead, ItemKey, RepoTab, StackHead, StripItem, StripLayout, StripState};
use crate::explorer::text::UI_FONT;
use crate::explorer::theme::Palette;
use crate::strip::{hidden_items, FollowStrip};

/// Branch names are the first thing a narrower window gives up.
const BRANCH_MIN_WINDOW: Pixels = px(1280.);
const MENU_WIDTH: Pixels = px(256.);
const MENU_MAX_HEIGHT: Pixels = px(384.);
const TILE: Pixels = px(16.);
/// A drag held this near an end of the strip scrolls it.
const EDGE: Pixels = px(28.);
const EDGE_STEP: Pixels = px(8.);
const EDGE_EVERY: Duration = Duration::from_millis(16);
/// How long a drag rests on a collapsed group before that opens.
const HOVER_OPENS: Duration = Duration::from_millis(400);

#[derive(Clone, Copy, Debug, PartialEq, gpui::Action)]
#[action(namespace = waylode_repo_tabs, no_json)]
pub enum StripCommand {
    Previous,
    Next,
    First,
    Last,
    Choose,
    Close,
    Unfold,
    Fold,
    MoveLeft,
    MoveRight,
    Pin,
    Menu,
}

/// Steps between the tabs, the "N more" button and what is around the strip.
#[derive(Clone, Copy, Debug, PartialEq, gpui::Action)]
#[action(namespace = waylode_repo_tabs, no_json)]
pub enum StopCommand {
    Next,
    Previous,
}

#[derive(Clone, Copy, Debug, PartialEq, gpui::Action)]
#[action(namespace = waylode_repo_tabs, no_json)]
pub enum MenuCommand {
    Previous,
    Next,
    First,
    Last,
    Choose,
    Dismiss,
    /// Opens the page a row leads to, and goes back from it.
    Into,
    Back,
}

/// The marks after a name.
#[derive(Clone, Copy)]
struct Marks {
    dirty: bool,
    conflicts: usize,
    terminals: usize,
}

impl Marks {
    /// Drawn text is not in the accessibility tree, so names carry the marks.
    fn describe(self, label: &mut String) {
        if self.dirty {
            label.push_str(", uncommitted changes");
        }
        for (count, one) in [
            (self.conflicts, "conflicted file"),
            (self.terminals, "terminal session"),
        ] {
            if count > 0 {
                label.push_str(&format!(", {count} {one}{}", plural(count, "s")));
            }
        }
    }

    fn draw(self, row: Stateful<Div>, palette: &Palette) -> Stateful<Div> {
        row.when(self.conflicts > 0, |row| {
            let count = format!("!{}", self.conflicts);
            row.child(div().flex_none().text_color(palette.danger).child(count))
        })
        .when(self.terminals > 0, |row| {
            let count = format!(">_{}", self.terminals);
            row.child(
                div()
                    .flex_none()
                    .text_size(px(10.))
                    .text_color(palette.accent)
                    .child(count),
            )
        })
        .when(self.dirty, |row| {
            row.child(
                div()
                    .flex_none()
                    .size(px(6.))
                    .rounded_full()
                    .bg(palette.warn),
            )
        })
    }
}

fn plural(count: usize, end: &'static str) -> &'static str {
    if count == 1 {
        ""
    } else {
        end
    }
}

/// A tab or a stack that the strip has no room for.
struct HiddenUnit {
    id: String,
    label: String,
    branch: Option<String>,
    marks: Marks,
}

/// The tab or stack being dragged, and what is drawn under the pointer.
#[derive(Clone)]
struct DraggedUnit {
    key: ItemKey,
    label: SharedString,
}

struct Ghost(SharedString);

impl Render for Ghost {
    fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(window);
        div()
            .px(px(10.))
            .py(px(4.))
            .rounded_full()
            .border_1()
            .border_color(palette.accent)
            .bg(palette.surface)
            .text_color(palette.text)
            .text_size(px(12.))
            .font_family(UI_FONT)
            .child(self.0.clone())
    }
}

pub struct RepoTabsView {
    pub(super) state: StripState,
    layout: StripLayout,
    strip: FollowStrip<String>,
    /// Items the last layout could not show whole.
    hidden: HashSet<ItemKey>,
    /// Where the arrow keys are, when that is not the active tab.
    cursor: Option<ItemKey>,
    pub(super) focus: FocusHandle,
    pub(super) tab_menu: Option<TabMenu>,
    /// The unit a drag is over, and whether it is on its first half.
    drop_at: Option<(ItemKey, bool)>,
    /// The collapsed group a drag rests on, and the wait before it opens.
    drag_rest: Option<(String, Task<()>)>,
    /// Scrolls the strip while a drag is held at an end of it: to the left?
    edge_scroll: Option<(bool, Task<()>)>,
    /// By [`RepoTab::logo_key`].
    logos: HashMap<String, Arc<Image>>,
    menu_open: bool,
    menu_at: usize,
    menu_focus: FocusHandle,
    menu_scroll: ScrollHandle,
    /// Where the "N more" button was drawn.
    more_bounds: Rc<Cell<Bounds<Pixels>>>,
}

impl EventEmitter<RepoTabsEvent> for RepoTabsView {}

impl Focusable for RepoTabsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl RepoTabsView {
    pub fn new(state: StripState, cx: &mut Context<Self>) -> Self {
        Self {
            layout: state.layout(),
            state,
            strip: FollowStrip::default(),
            hidden: HashSet::new(),
            cursor: None,
            focus: cx.focus_handle().tab_stop(true),
            tab_menu: None,
            drop_at: None,
            drag_rest: None,
            edge_scroll: None,
            logos: HashMap::new(),
            menu_open: false,
            menu_at: 0,
            menu_focus: cx.focus_handle(),
            menu_scroll: ScrollHandle::new(),
            more_bounds: Rc::default(),
        }
    }

    pub fn state(&self) -> &StripState {
        &self.state
    }

    #[cfg(test)]
    pub(super) fn scroll_offset(&self) -> Pixels {
        self.strip.scroll.offset().x
    }

    pub fn logo(&self, key: &str) -> Option<&Arc<Image>> {
        self.logos.get(key)
    }

    /// Draws a repository's logo in place of its letters.
    pub fn set_logo(&mut self, key: String, logo: Arc<Image>, cx: &mut Context<Self>) {
        self.logos.insert(key, logo);
        cx.notify();
    }

    /// Draws new state. The strip scrolls only when another tab is active.
    pub fn set_state(&mut self, state: StripState, cx: &mut Context<Self>) {
        if self.state == state {
            return;
        }
        if self.state.active_id() != state.active_id() {
            self.cursor = None;
        }
        self.layout = state.layout();
        self.state = state;
        if let Some(cursor) = &self.cursor {
            if self.layout.position(&self.state, cursor).is_none() {
                self.cursor = None;
            }
        }
        cx.notify();
    }

    /// The tabs and stacks that are scrolled out of view, in strip order. A
    /// group's head only labels them, so it is not one.
    fn hidden_units(&self) -> Vec<HiddenUnit> {
        let is_hidden = |at: usize| {
            let key = self.layout.key(&self.state, at);
            key.is_some_and(|key| self.hidden.contains(&key))
        };
        let unit = |(at, item): (usize, &StripItem)| {
            if !is_hidden(at) {
                return None;
            }
            match item {
                StripItem::Group(_) => None,
                StripItem::Stack(stack) => {
                    let current = &self.state.tabs[stack.current];
                    Some(HiddenUnit {
                        id: current.id.clone(),
                        label: stack.label.clone(),
                        branch: current.branch.clone(),
                        marks: marks_of_stack(stack),
                    })
                }
                StripItem::Tab { tab, .. } => {
                    let tab = &self.state.tabs[*tab];
                    Some(HiddenUnit {
                        id: tab.id.clone(),
                        label: tab.label.clone(),
                        branch: tab.branch.clone(),
                        marks: marks_of_tab(tab),
                    })
                }
            }
        };
        self.layout
            .items
            .iter()
            .enumerate()
            .filter_map(unit)
            .collect()
    }

    fn set_hidden(
        &mut self,
        hidden: HashSet<ItemKey>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.hidden == hidden {
            return;
        }
        self.hidden = hidden;
        let count = self.hidden_units().len();
        if count == 0 {
            self.close_menu(window, cx);
        }
        self.menu_at = self.menu_at.min(count.saturating_sub(1));
        cx.notify();
    }

    pub(super) fn close_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.menu_open {
            return;
        }
        self.menu_open = false;
        // Focus would be lost with the menu, and the keyboard with it.
        if self.menu_focus.is_focused(window) {
            window.focus(&self.focus, cx);
        }
        cx.notify();
    }

    fn toggle_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu_open {
            self.close_menu(window, cx);
            return;
        }
        self.menu_open = true;
        self.menu_at = 0;
        self.menu_scroll = ScrollHandle::new();
        window.focus(&self.menu_focus, cx);
        cx.notify();
    }

    /// Opens a repository from the menu, and shows its tab even when it was
    /// already the active one.
    fn choose_hidden(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        self.close_menu(window, cx);
        self.strip.forget();
        cx.emit(RepoTabsEvent::Activate { id });
        cx.notify();
    }

    fn run_menu(&mut self, command: &MenuCommand, window: &mut Window, cx: &mut Context<Self>) {
        let mut units = self.hidden_units();
        let count = units.len();
        if count == 0 || *command == MenuCommand::Dismiss {
            self.close_menu(window, cx);
            return;
        }
        self.menu_at = match command {
            MenuCommand::Previous => (self.menu_at + count - 1) % count,
            MenuCommand::Next => (self.menu_at + 1) % count,
            MenuCommand::First => 0,
            MenuCommand::Last => count - 1,
            MenuCommand::Into | MenuCommand::Back => return,
            MenuCommand::Choose | MenuCommand::Dismiss => {
                let unit = units.swap_remove(self.menu_at.min(count - 1));
                self.choose_hidden(unit.id, window, cx);
                return;
            }
        };
        self.menu_scroll.scroll_to_item(self.menu_at);
        cx.notify();
    }

    /// The item the keys act on: where they were moved to, else the active one.
    fn cursor_at(&self) -> Option<usize> {
        let cursor = self.cursor.as_ref();
        cursor
            .and_then(|key| self.layout.position(&self.state, key))
            .or_else(|| self.layout.active_item(&self.state))
            .or_else(|| (!self.layout.items.is_empty()).then_some(0))
    }

    fn run_strip(&mut self, command: &StripCommand, window: &mut Window, cx: &mut Context<Self>) {
        let Some(at) = self.cursor_at() else {
            return;
        };
        let count = self.layout.items.len();
        let to = match command {
            StripCommand::Previous => (at + count - 1) % count,
            StripCommand::Next => (at + 1) % count,
            StripCommand::First => 0,
            StripCommand::Last => count - 1,
            StripCommand::Choose => return self.choose(at, cx),
            StripCommand::Close => {
                if let StripItem::Tab { tab, .. } = &self.layout.items[at] {
                    let id = self.state.tabs[*tab].id.clone();
                    // The next tab takes the place of the one that goes.
                    let beside = if at + 1 < count {
                        at + 1
                    } else {
                        at.saturating_sub(1)
                    };
                    self.cursor = self.layout.key(&self.state, beside);
                    cx.emit(close_one(id));
                }
                return;
            }
            StripCommand::Unfold | StripCommand::Fold => {
                return self.set_open(at, *command == StripCommand::Unfold, cx);
            }
            StripCommand::MoveLeft | StripCommand::MoveRight => {
                let Some(key) = self.layout.key(&self.state, at) else {
                    return;
                };
                let right = *command == StripCommand::MoveRight;
                if let Some(order) = self.state.moved_by(&key, right) {
                    self.cursor = Some(key.clone());
                    cx.emit(RepoTabsEvent::Arrange {
                        order,
                        regroup: None,
                    });
                    self.strip.forget();
                }
                return;
            }
            StripCommand::Pin => {
                if let StripItem::Tab { tab, .. } = &self.layout.items[at] {
                    let tab = &self.state.tabs[*tab];
                    cx.emit(RepoTabsEvent::SetPinned {
                        id: tab.id.clone(),
                        pinned: !tab.pinned,
                    });
                }
                return;
            }
            StripCommand::Menu => {
                let under = self.strip.scroll.bounds_for_item(at);
                let under = under.map(|item| item.bottom_left() + self.strip.scroll.offset());
                if let (Some(key), Some(under)) = (self.layout.key(&self.state, at), under) {
                    self.open_tab_menu(key, under + point(px(0.), px(4.)), window, cx);
                }
                return;
            }
        };
        self.cursor = self.layout.key(&self.state, to);
        self.strip.scroll.scroll_to_item(to);
        cx.notify();
    }

    /// Opens a tab or a folded stack's checkout; shows or hides what a head
    /// stands for.
    fn choose(&mut self, at: usize, cx: &mut Context<Self>) {
        self.cursor = None;
        match &self.layout.items[at] {
            StripItem::Tab { tab, .. } => {
                let id = self.state.tabs[*tab].id.clone();
                cx.emit(RepoTabsEvent::Activate { id });
            }
            StripItem::Stack(stack) if !stack.expanded => {
                let id = self.state.tabs[stack.current].id.clone();
                cx.emit(RepoTabsEvent::Activate { id });
            }
            StripItem::Stack(_) => self.set_open(at, false, cx),
            StripItem::Group(group) => {
                let open = group.opens();
                self.set_open(at, open, cx);
            }
        }
        cx.notify();
    }

    fn set_open(&mut self, at: usize, open: bool, cx: &mut Context<Self>) {
        let event = match &self.layout.items[at] {
            StripItem::Group(head) if head.opens() == open => RepoTabsEvent::SetGroupOpen {
                group: head.name.clone(),
                open,
            },
            StripItem::Stack(head) if head.expanded != open => RepoTabsEvent::SetStackOpen {
                key: head.key.clone(),
                open,
            },
            _ => return,
        };
        // The keys stay on the head, wherever the active tab is.
        self.cursor = self.layout.key(&self.state, at);
        cx.emit(event);
        cx.notify();
    }

    /// A drag moved. Remembers which half of which unit it is over.
    fn drag_over_unit(
        &mut self,
        key: &ItemKey,
        event: &DragMoveEvent<DraggedUnit>,
        cx: &mut Context<Self>,
    ) {
        let at = event.event.position;
        let is_here = event.bounds.contains(&at);
        if !is_here {
            if self.drop_at.as_ref().is_some_and(|(there, _)| there == key) {
                self.drop_at = None;
                cx.notify();
            }
            return;
        }
        let before = at.x < event.bounds.center().x;
        let source = &event.drag(cx).key;
        let plan = self.state.plan_drop(source, key, before);
        let drop_at = plan.map(|_| (key.clone(), before));
        if self.drop_at != drop_at {
            self.drop_at = drop_at;
            cx.notify();
        }
    }

    /// Opens a collapsed group that a drag rests on, unless the drag is of
    /// something in it already.
    fn drag_over_group(
        &mut self,
        group: &GroupHead,
        event: &DragMoveEvent<DraggedUnit>,
        cx: &mut Context<Self>,
    ) {
        let is_resting = |this: &Self| {
            let rest = this.drag_rest.as_ref();
            rest.is_some_and(|(name, _)| *name == group.name)
        };
        if !event.bounds.contains(&event.event.position) {
            if is_resting(self) {
                self.drag_rest = None;
            }
            return;
        }
        let from = self.state.group_under(&event.drag(cx).key).flatten();
        if !group.opens() || is_resting(self) || from.as_ref() == Some(&group.name) {
            return;
        }
        let name = group.name.clone();
        let wait = cx.spawn(async move |this, cx| {
            cx.background_executor().timer(HOVER_OPENS).await;
            // The view went with its window: there is nothing to open.
            let _ = this.update(cx, |this, cx| {
                if let Some((group, _)) = this.drag_rest.take() {
                    if cx.has_active_drag() {
                        cx.emit(RepoTabsEvent::SetGroupOpen { group, open: true });
                    }
                }
            });
        });
        self.drag_rest = Some((name, wait));
    }

    fn drop_on_unit(&mut self, source: &ItemKey, cx: &mut Context<Self>) {
        self.drag_rest = None;
        let Some((target, before)) = self.drop_at.take() else {
            return;
        };
        if let Some(plan) = self.state.plan_drop(source, &target, before) {
            let ids = self.state.tabs_under(source);
            cx.emit(RepoTabsEvent::Arrange {
                order: plan.order,
                regroup: plan.group.map(|group| (ids, group)),
            });
        }
        cx.notify();
    }

    fn drop_on_group(&mut self, source: &ItemKey, group: &str, cx: &mut Context<Self>) {
        (self.drag_rest, self.drop_at) = (None, None);
        if self.state.group_under(source).flatten().as_deref() != Some(group) {
            cx.emit(RepoTabsEvent::SetGroup {
                ids: self.state.tabs_under(source),
                group: Some(group.to_string()),
            });
        }
        cx.notify();
    }

    /// Scrolls the strip under a drag held at one of its ends.
    fn drag_at_edge(&mut self, event: &DragMoveEvent<DraggedUnit>, cx: &mut Context<Self>) {
        let (at, strip) = (event.event.position, event.bounds);
        if !strip.contains(&at) || strip.size.width < EDGE * 3. {
            self.edge_scroll = None;
            return;
        }
        let left = at.x < strip.left() + EDGE;
        if !left && at.x <= strip.right() - EDGE {
            self.edge_scroll = None;
            return;
        }
        if self.edge_scroll.as_ref().is_some_and(|(on, _)| *on == left) {
            return;
        }
        // A pointer held still sends nothing, so the strip moves by itself.
        let scroll = cx.spawn(async move |this, cx| loop {
            let moved = this.update(cx, |this, cx| this.step_at_edge(left, cx));
            if !matches!(moved, Ok(true)) {
                return;
            }
            cx.background_executor().timer(EDGE_EVERY).await;
        });
        self.edge_scroll = Some((left, scroll));
    }

    /// Moves the strip one step under a drag; `false` once there is none, or
    /// nowhere further to go.
    fn step_at_edge(&mut self, left: bool, cx: &mut Context<Self>) -> bool {
        let scroll = &self.strip.scroll;
        let (mut offset, was) = (scroll.offset(), scroll.offset().x);
        let step = if left { EDGE_STEP } else { -EDGE_STEP };
        offset.x = (was + step).clamp(-scroll.max_offset().x, px(0.));
        if !cx.has_active_drag() || offset.x == was {
            self.edge_scroll = None;
            return false;
        }
        scroll.set_offset(offset);
        cx.notify();
        true
    }

    /// Lets a tab or a stack be dragged, and be dropped on.
    fn movable(
        &self,
        row: Stateful<Div>,
        key: ItemKey,
        label: &str,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let dragged = DraggedUnit {
            key: key.clone(),
            label: label.to_string().into(),
        };
        let side = self.drop_at.as_ref().filter(|(there, _)| *there == key);
        let side = side.filter(|_| cx.has_active_drag()).map(|(_, side)| *side);
        let accent = palette.accent;
        row.relative()
            .on_drag(dragged, |unit, _, _, cx| {
                let label = unit.label.clone();
                cx.new(|_| Ghost(label))
            })
            .on_drag_move(cx.listener(move |this, event, _, cx| {
                this.drag_over_unit(&key, event, cx);
            }))
            .on_drop(cx.listener(|this, unit: &DraggedUnit, _, cx| {
                this.drop_on_unit(&unit.key, cx);
            }))
            .children(side.map(|before| {
                div()
                    .debug_selector(|| "repo-drop-mark".to_string())
                    .absolute()
                    .top(px(2.))
                    .bottom(px(2.))
                    .w(px(2.))
                    .bg(accent)
                    .map(|mark| {
                        if before {
                            mark.left(px(-4.))
                        } else {
                            mark.right(px(-4.))
                        }
                    })
            }))
    }

    /// The repository's logo, or its letters on a tile.
    fn tile(&self, tab: &RepoTab, stacked: bool) -> Div {
        let name = tab.repository_name();
        let color = self.state.color_of(tab);
        let color = color.unwrap_or_else(|| TabColor::of_name(&name));
        let radius = px(4.);
        let tile = div()
            .relative()
            .flex_none()
            .size(TILE)
            .when(stacked, |this| {
                // A second tile behind: several checkouts.
                this.child(
                    div()
                        .absolute()
                        .left(px(3.))
                        .top(px(-3.))
                        .size_full()
                        .rounded(radius)
                        .opacity(0.45)
                        .bg(rgb(color.ink())),
                )
            });
        let front = div()
            .absolute()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .overflow_hidden()
            .rounded(radius);
        tile.child(match self.logos.get(&tab.logo_key()) {
            Some(logo) => front.child(img(logo.clone()).size(TILE)),
            None => front
                .bg(rgb(color.ink()))
                .text_color(rgb(color.on_ink()))
                .text_size(px(8.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(initials(&name)),
        })
    }

    /// The parts every item shares.
    fn item(&self, at: usize, look: &Look, cx: &mut Context<Self>) -> Stateful<Div> {
        let palette = look.palette;
        let (hover, accent) = (palette.hover, palette.accent);
        let is_cursor = look.cursor == Some(at);
        div()
            .id(("repo-tab", at))
            .debug_selector(move || format!("repo-tab-{at}"))
            .group("repo-tab")
            .aria_position_in_set(at + 1)
            .aria_size_of_set(self.layout.items.len())
            .when(is_cursor, |this| this.aria_active_descendant())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(px(28.))
            .px(px(8.))
            .rounded_full()
            .border_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .text_color(palette.muted)
            .cursor_pointer()
            .hover(move |style| style.bg(hover))
            .when(is_cursor && look.focused, |this| this.border_color(accent))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    if let Some(key) = this.layout.key(&this.state, at) {
                        this.open_tab_menu(key, event.position, window, cx);
                    }
                }),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                window.focus(&this.focus, cx);
                this.choose(at, cx);
            }))
    }

    fn render_tab(
        &self,
        at: usize,
        tab: &RepoTab,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = look.palette;
        let marks = marks_of_tab(tab);
        let mut label = tab.label.clone();
        if let Some(branch) = &tab.branch {
            label.push_str(&format!(" on {branch}"));
        }
        marks.describe(&mut label);
        if tab.pinned {
            label.push_str(", pinned");
        }
        let color = self.state.color_of(tab);
        if let Some(color) = color {
            label.push_str(&format!(", {}", color.label()));
        }
        if let Some(error) = &tab.error {
            label.push_str(&format!(", {error}"));
        }
        let (middle, close) = (tab.id.clone(), tab.id.clone());
        let hover = palette.hover;
        let row = self.item(at, look, cx);
        let row = self
            .movable(row, ItemKey::Tab(tab.id.clone()), &tab.label, palette, cx)
            .role(Role::Tab)
            .aria_label(label)
            .aria_description(tab.path.clone())
            .aria_selected(tab.active)
            .when(tab.active, |this| {
                this.bg(palette.selection)
                    .border_color(palette.accent)
                    .text_color(palette.text)
            })
            .when(tab.error.is_some(), |this| this.text_color(palette.danger))
            .on_aux_click(cx.listener(move |_, event: &ClickEvent, _, cx| {
                if event.is_middle_click() {
                    cx.emit(close_one(middle.clone()));
                }
            }))
            .when(tab.pinned, |this| {
                this.child(div().text_color(palette.accent).child("\u{2022}"))
            })
            .child(self.tile(tab, false))
            .child(name(&tab.label))
            .children(look.branch(tab.branch.as_deref()))
            .children(color.map(color_bar));
        marks.draw(row, palette).child(
            div()
                .id("repo-tab-close")
                .debug_selector(move || format!("repo-tab-close-{at}"))
                .role(Role::Button)
                .aria_label(format!("Close {}", tab.label))
                .flex_none()
                .px(px(4.))
                .rounded_full()
                .when(!tab.active, |this| {
                    this.opacity(0.)
                        .group_hover("repo-tab", |style| style.opacity(1.))
                })
                .hover(move |style| style.bg(hover))
                .child("\u{d7}")
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(close_one(close.clone()));
                })),
        )
    }

    fn render_stack(
        &self,
        at: usize,
        stack: &StackHead,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = look.palette;
        let count = stack.members.len();
        let current = &self.state.tabs[stack.current];
        let (checkout, is_primary) = self.state.checkout_name(stack, stack.current);
        let row = self.item(at, look, cx);
        let row = self
            .movable(
                row,
                ItemKey::Stack(stack.key.clone()),
                &stack.label,
                palette,
                cx,
            )
            .aria_expanded(stack.expanded);
        if stack.expanded {
            let label = &stack.label;
            return row
                .role(Role::Button)
                .aria_label(format!("{label}, {count} checkouts shown as tabs"))
                .when(stack.has_active, |this| this.text_color(palette.accent))
                .child(chevron(true))
                .child(self.tile(current, true))
                .child(name(&stack.label))
                .child(tally(count));
        }
        let marks = marks_of_stack(stack);
        let place = if is_primary {
            "primary checkout".to_string()
        } else {
            format!("worktree {checkout}")
        };
        let mut label = format!("{}, {place}", stack.label);
        if let Some(branch) = &current.branch {
            label.push_str(&format!(" on {branch}"));
        }
        label.push_str(&format!(", {count} checkouts"));
        marks.describe(&mut label);
        let place = if is_primary {
            look.branch(current.branch.as_deref())
        } else {
            Some(small(checkout))
        };
        let key = stack.key.clone();
        let hover = palette.hover;
        let row = row
            .role(Role::Tab)
            .aria_label(label)
            .aria_selected(stack.has_active)
            .when(stack.has_active, |this| {
                this.bg(palette.selection)
                    .border_color(palette.accent)
                    .text_color(palette.text)
            })
            .child(self.tile(current, true))
            .child(name(&stack.label))
            .children(place)
            .children(self.state.color_of(current).map(color_bar));
        marks.draw(row, palette).child(
            div()
                .id("repo-stack-unfold")
                .debug_selector(move || format!("repo-stack-unfold-{at}"))
                .role(Role::Button)
                .aria_label(format!(
                    "Show the {count} checkouts of {} as tabs",
                    stack.label
                ))
                .flex_none()
                .px(px(4.))
                .rounded_full()
                .hover(move |style| style.bg(hover))
                .child(format!("{count} \u{25b8}"))
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(RepoTabsEvent::SetStackOpen {
                        key: key.clone(),
                        open: true,
                    });
                })),
        )
    }

    fn render_group(
        &self,
        at: usize,
        group: &GroupHead,
        look: &Look,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let palette = look.palette;
        let marks = Marks {
            dirty: group.dirty,
            conflicts: group.conflicts,
            terminals: group.terminals,
        };
        let end = if group.count == 1 { "y" } else { "ies" };
        let mut label = format!("Group {}, {} repositor{end}", group.name, group.count);
        if group.collapsed {
            label.push_str(", collapsed");
        } else if group.inactive_hidden > 0 {
            label.push_str(&format!(", {} inactive collapsed", group.inactive_hidden));
        }
        if group.opens() && group.pinned > 0 {
            label.push_str(&format!(", {} pinned shown", group.pinned));
        }
        marks.describe(&mut label);
        let color = self.state.group_colors.get(&group.name).copied();
        if let Some(color) = color {
            label.push_str(&format!(", {}", color.label()));
        }
        let (over, into) = (group.clone(), group.name.clone());
        let hover = palette.selection;
        let row = self
            .item(at, look, cx)
            .on_drag_move(cx.listener(move |this, event, _, cx| {
                this.drag_over_group(&over, event, cx);
            }))
            .drag_over::<DraggedUnit>(move |style, _, _, _| style.bg(hover))
            .on_drop(cx.listener(move |this, unit: &DraggedUnit, _, cx| {
                this.drop_on_group(&unit.key, &into, cx);
            }))
            .role(Role::Button)
            .aria_label(label)
            .aria_expanded(!group.collapsed)
            .rounded(px(8.))
            .when(group.has_active, |this| this.text_color(palette.accent))
            .child(chevron(!group.opens()))
            .children(color.map(|color| div().size(px(8.)).rounded_full().bg(rgb(color.ink()))))
            .child(name(&group.name))
            .child(tally(group.count));
        marks.draw(row, palette)
    }

    fn render_more(&self, count: usize, palette: &Palette, cx: &mut Context<Self>) -> Div {
        let (hover, accent) = (palette.hover, palette.accent);
        let end = if count == 1 { "y" } else { "ies" };
        let bounds = self.more_bounds.clone();
        div()
            .flex_none()
            .on_children_prepainted(move |children, _, _| {
                if let Some(button) = children.first() {
                    bounds.set(*button);
                }
            })
            .child(
                div()
                    .id("repo-overflow")
                    .debug_selector(|| "repo-overflow".to_string())
                    .role(Role::Button)
                    .aria_label(format!("{count} more repositor{end}"))
                    .aria_description("Repositories scrolled out of view")
                    .aria_expanded(self.menu_open)
                    .focusable()
                    .tab_stop(true)
                    .h(px(28.))
                    .px(px(8.))
                    .flex()
                    .items_center()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(palette.border)
                    .cursor_pointer()
                    .hover(move |style| style.bg(hover))
                    .focus(move |style| style.border_color(accent))
                    .child(format!("{count} more \u{25be}"))
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_menu(window, cx))),
            )
    }

    fn render_menu(
        &self,
        units: &[HiddenUnit],
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover = palette.hover;
        let rows = units.iter().enumerate().map(|(at, unit)| {
            let mut label = unit.label.clone();
            if let Some(branch) = &unit.branch {
                label.push_str(&format!(" on {branch}"));
            }
            unit.marks.describe(&mut label);
            let id = unit.id.clone();
            let row = div()
                .id(("repo-overflow-row", at))
                .debug_selector(move || format!("repo-overflow-row-{at}"))
                .role(Role::MenuItem)
                .aria_label(label)
                .when(at == self.menu_at, |this| {
                    this.aria_active_descendant().bg(palette.selection)
                })
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .py(px(5.))
                .rounded(px(5.))
                .cursor_pointer()
                .hover(move |style| style.bg(hover))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.choose_hidden(id.clone(), window, cx);
                }))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(unit.label.clone()),
                )
                .children(unit.branch.as_deref().map(small));
            unit.marks.draw(row, palette)
        });
        let button = self.more_bounds.get();
        let bounds = self.more_bounds.clone();
        deferred(
            anchored()
                .anchor(Anchor::TopRight)
                .position(button.bottom_right() + point(px(0.), px(6.)))
                .snap_to_window_with_margin(px(8.))
                .child(
                    div()
                        .id("repo-overflow-menu")
                        .debug_selector(|| "repo-overflow-menu".to_string())
                        .key_context("RepoTabsMenu")
                        .track_focus(&self.menu_focus)
                        .role(Role::Menu)
                        .aria_label("Repositories scrolled out of view")
                        .on_action(cx.listener(Self::run_menu))
                        .occlude()
                        .on_mouse_down_out(cx.listener(
                            move |this, event: &MouseDownEvent, window, cx| {
                                // A press on the button closes the menu itself.
                                if !bounds.get().contains(&event.position) {
                                    this.close_menu(window, cx);
                                }
                            },
                        ))
                        .w(MENU_WIDTH)
                        .max_h(MENU_MAX_HEIGHT)
                        .overflow_y_scroll()
                        .track_scroll(&self.menu_scroll)
                        .flex()
                        .flex_col()
                        .p(px(4.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(palette.border)
                        .bg(palette.surface)
                        .shadow_lg()
                        .children(rows),
                ),
        )
    }
}

/// What every item is drawn with.
struct Look<'a> {
    palette: &'a Palette,
    cursor: Option<usize>,
    focused: bool,
    branches: bool,
}

impl Look<'_> {
    fn branch(&self, branch: Option<&str>) -> Option<AnyElement> {
        branch.filter(|_| self.branches).map(small)
    }
}

/// A tab's colour, along its lower edge.
fn color_bar(color: TabColor) -> Div {
    div()
        .absolute()
        .left(px(12.))
        .right(px(12.))
        .bottom(px(1.))
        .h(px(2.))
        .rounded_full()
        .bg(rgb(color.ink()))
}

fn close_one(id: String) -> RepoTabsEvent {
    RepoTabsEvent::Close {
        ids: vec![id],
        keep: None,
    }
}

fn marks_of_tab(tab: &RepoTab) -> Marks {
    Marks {
        dirty: tab.dirty,
        conflicts: tab.conflicts,
        terminals: tab.terminals,
    }
}

fn marks_of_stack(stack: &StackHead) -> Marks {
    Marks {
        dirty: stack.dirty,
        conflicts: stack.conflicts,
        terminals: stack.terminals,
    }
}

fn name(text: &str) -> Div {
    div()
        .flex_none()
        .whitespace_nowrap()
        .font_weight(FontWeight::MEDIUM)
        .child(SharedString::from(text.to_string()))
}

/// A branch or a checkout, beside the name.
fn small(text: &str) -> AnyElement {
    div()
        .max_w(px(160.))
        .truncate()
        .text_size(px(10.))
        .opacity(0.8)
        .child(SharedString::from(text.to_string()))
        .into_any_element()
}

fn tally(count: usize) -> Div {
    div()
        .text_size(px(10.))
        .opacity(0.7)
        .child(format!("({count})"))
}

fn chevron(open: bool) -> Div {
    div()
        .flex_none()
        .w(px(10.))
        .child(if open { "\u{25be}" } else { "\u{25b8}" })
}

impl Render for RepoTabsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::of(window);
        let active = self.state.active_id().cloned();
        let active_at = self.layout.active_item(&self.state);
        self.strip.follow(active.as_ref(), active_at);

        let look = Look {
            palette: &palette,
            cursor: self.cursor_at(),
            focused: self.focus.is_focused(window),
            branches: window.viewport_size().width >= BRANCH_MIN_WINDOW,
        };
        let items: Vec<_> = self
            .layout
            .items
            .iter()
            .enumerate()
            .map(|(at, item)| match item {
                StripItem::Group(group) => self.render_group(at, group, &look, cx),
                StripItem::Stack(stack) => self.render_stack(at, stack, &look, cx),
                StripItem::Tab { tab, .. } => {
                    self.render_tab(at, &self.state.tabs[*tab], &look, cx)
                }
            })
            .collect();

        // What fits is known only once the strip is laid out, and it changes
        // with the window and the wheel as well as with the tabs.
        let scroll = self.strip.scroll.clone();
        let view = cx.entity().downgrade();
        let measure = move |_: Vec<Bounds<Pixels>>, window: &mut Window, cx: &mut App| {
            let Some(strong) = view.upgrade() else {
                return;
            };
            let this = strong.read(cx);
            let hidden: HashSet<ItemKey> = hidden_items(&scroll)
                .into_iter()
                .filter_map(|at| this.layout.key(&this.state, at))
                .collect();
            if hidden != this.hidden {
                let view = view.clone();
                window.defer(cx, move |window, cx| {
                    // The view went with its window: there is nothing to tell.
                    let _ = view.update(cx, |this, cx| this.set_hidden(hidden, window, cx));
                });
            }
        };

        let tab_menu = self.render_tab_menu(&palette, cx);
        let units = self.hidden_units();
        let menu =
            (self.menu_open && !units.is_empty()).then(|| self.render_menu(&units, &palette, cx));
        div()
            .id("repo-strip")
            .debug_selector(|| "repo-strip".to_string())
            .key_context("RepoStrip")
            .on_action(|command: &StopCommand, window, cx| match command {
                StopCommand::Next => window.focus_next(cx),
                StopCommand::Previous => window.focus_prev(cx),
            })
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .w_full()
            .h(px(40.))
            .px(px(8.))
            .bg(palette.bg)
            .border_b_1()
            .border_color(palette.border)
            .text_color(palette.text)
            .font_family(UI_FONT)
            .text_size(px(12.))
            .child(
                div()
                    .on_children_prepainted(measure)
                    .id("repo-tabs")
                    .debug_selector(|| "repo-tabs".to_string())
                    .key_context("RepoTabs")
                    .track_focus(&self.focus)
                    .role(Role::TabList)
                    .aria_label("Repositories")
                    .on_action(cx.listener(Self::run_strip))
                    .on_drag_move(cx.listener(|this, event, _, cx| this.drag_at_edge(event, cx)))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .h_full()
                    .min_w_0()
                    .overflow_x_scroll()
                    .track_scroll(&self.strip.scroll)
                    .children(items),
            )
            .children(tab_menu)
            .when(!units.is_empty(), |this| {
                this.child(self.render_more(units.len(), &palette, cx))
            })
            .children(menu)
    }
}
