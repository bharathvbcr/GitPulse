// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The menu of a tab, a stack or a group: what it offers, and how it is drawn.

use gpui::{
    anchored, deferred, div, prelude::*, px, rgb, AnyElement, ClipboardItem, Context, Entity,
    FocusHandle, Focusable, MouseDownEvent, Pixels, Point, Role, ScrollHandle, Subscription,
    Window,
};

use super::arrange::RepoTabsEvent;
use super::color::TabColor;
use super::model::{ItemKey, StripItem, StripState};
use super::view::{MenuCommand, RepoTabsView};
use crate::explorer::filter_input::FilterInput;
use crate::explorer::theme::Palette;

const WIDTH: Pixels = px(232.);
const MAX_HEIGHT: Pixels = px(420.);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Page {
    Actions,
    Groups,
    Colors,
    /// The name of a group to make, or a new one for the group it is on.
    Name,
}

/// What choosing a row does.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Act {
    Send(RepoTabsEvent),
    Copy(String),
    Open(Page),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub label: String,
    /// `None` shows the row without letting it be chosen.
    pub act: Option<Act>,
    /// A colour shown before the label.
    pub color: Option<TabColor>,
    pub checked: bool,
    /// Starts a part of the menu.
    pub apart: bool,
}

impl Row {
    fn new(label: impl Into<String>, act: Act) -> Self {
        Self {
            label: label.into(),
            act: Some(act),
            color: None,
            checked: false,
            apart: false,
        }
    }

    fn send(label: impl Into<String>, event: RepoTabsEvent) -> Self {
        Self::new(label, Act::Send(event))
    }

    fn apart(mut self) -> Self {
        self.apart = true;
        self
    }

    fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }
}

fn close(ids: Vec<String>, keep: Option<&str>) -> RepoTabsEvent {
    RepoTabsEvent::Close {
        ids,
        keep: keep.map(str::to_string),
    }
}

/// "3 tabs".
fn count_of(count: usize, one: &str) -> String {
    format!("{count} {one}{}", if count == 1 { "" } else { "s" })
}

fn edge_row(state: &StripState, key: &ItemKey, last: bool) -> Row {
    let order = state
        .can_move(key, last)
        .then(|| state.moved_to_edge(key, last))
        .flatten();
    let mut row = Row::send(
        if last { "Move to end" } else { "Move to start" },
        RepoTabsEvent::Arrange {
            order: order.clone().unwrap_or_default(),
            regroup: None,
        },
    );
    if order.is_none() {
        row.act = None;
    }
    row
}

fn tab_rows(state: &StripState, id: &str) -> Vec<Row> {
    let Some(at) = state.tabs.iter().position(|tab| tab.id == id) else {
        return Vec::new();
    };
    let tab = &state.tabs[at];
    let (one, key) = (vec![tab.id.clone()], ItemKey::Tab(tab.id.clone()));
    let pin = RepoTabsEvent::SetPinned {
        id: tab.id.clone(),
        pinned: !tab.pinned,
    };
    let grouped = tab.group.is_some();
    let group = if grouped {
        "Change group \u{203a}"
    } else {
        "Add to group \u{203a}"
    };
    let ids = |tabs: &[super::RepoTab]| tabs.iter().map(|tab| tab.id.clone()).collect::<Vec<_>>();
    let others: Vec<String> = ids(&state.tabs)
        .into_iter()
        .filter(|other| other != id)
        .collect();
    let right = ids(&state.tabs[at + 1..]);

    let mut rows = vec![
        Row::send(if tab.pinned { "Unpin tab" } else { "Pin tab" }, pin),
        Row {
            color: state.color_of(tab),
            ..Row::new("Tab color \u{203a}", Act::Open(Page::Colors))
        },
        edge_row(state, &key, false).apart(),
        edge_row(state, &key, true),
        Row::new(group, Act::Open(Page::Groups)).apart(),
    ];
    if grouped {
        rows.push(Row::send(
            "Remove from group",
            RepoTabsEvent::SetGroup {
                ids: one.clone(),
                group: None,
            },
        ));
    }
    rows.push(Row::new("Copy path", Act::Copy(tab.path.clone())).apart());
    rows.push(Row::send("Close", close(one, None)).apart());
    for (label, ids) in [("Close others", others), ("Close tabs to the right", right)] {
        let mut row = Row::send(label, close(ids.clone(), Some(id)));
        if ids.is_empty() {
            row.act = None;
        }
        rows.push(row);
    }
    rows
}

fn stack_rows(state: &StripState, key: &str) -> Vec<Row> {
    let layout = state.layout();
    let head = layout.items.iter().find_map(|item| match item {
        StripItem::Stack(head) if head.key == key => Some(head),
        _ => None,
    });
    let Some(head) = head else {
        return Vec::new();
    };
    let mut rows: Vec<Row> = head
        .members
        .iter()
        .map(|at| {
            let (name, primary) = state.checkout_name(head, *at);
            let tab = &state.tabs[*at];
            let mut label = if primary { "Primary checkout" } else { name }.to_string();
            if let Some(branch) = &tab.branch {
                label.push_str(&format!(" \u{b7} {branch}"));
            }
            if tab.dirty {
                label.push_str(" \u{2022}");
            }
            let id = tab.id.clone();
            Row::send(label, RepoTabsEvent::Activate { id }).checked(tab.active)
        })
        .collect();
    let unfold = if head.expanded {
        "Fold into one tab"
    } else {
        "Show as tabs"
    };
    let open = RepoTabsEvent::SetStackOpen {
        key: key.to_string(),
        open: !head.expanded,
    };
    rows.push(Row::send(unfold, open).apart());
    let item = ItemKey::Stack(key.to_string());
    rows.push(edge_row(state, &item, false));
    rows.push(edge_row(state, &item, true));
    let ids = state.tabs_under(&item);
    let shown = state.tabs[head.current].id.clone();
    let others: Vec<String> = ids.iter().filter(|id| **id != shown).cloned().collect();
    rows.push(Row::send("Close other checkouts", close(others, Some(&shown))).apart());
    let all = format!("Close all {} checkouts", ids.len());
    rows.push(Row::send(all, close(ids, None)));
    rows
}

fn group_rows(state: &StripState, name: &str) -> Vec<Row> {
    let layout = state.layout();
    let head = layout.items.iter().find_map(|item| match item {
        StripItem::Group(head) if head.name == name => Some(head),
        _ => None,
    });
    let Some(head) = head else {
        return Vec::new();
    };
    let group = name.to_string();
    let open = head.opens();
    let fold = if open {
        "Expand group"
    } else {
        "Collapse group"
    };
    let ids = state.tabs_in(name);
    let others: Vec<String> = state
        .tabs
        .iter()
        .filter(|tab| tab.group.is_some() && !ids.contains(&tab.id))
        .map(|tab| tab.id.clone())
        .collect();
    let loose: Vec<String> = state
        .tabs
        .iter()
        .filter(|tab| tab.group.is_none())
        .map(|tab| tab.id.clone())
        .collect();

    let mut rows = vec![
        Row::send(
            fold,
            RepoTabsEvent::SetGroupOpen {
                group: group.clone(),
                open,
            },
        ),
        Row::send(
            "Expand all groups",
            RepoTabsEvent::SetAllGroupsOpen { open: true },
        ),
        Row::send(
            "Collapse all groups",
            RepoTabsEvent::SetAllGroupsOpen { open: false },
        ),
        Row {
            color: state.group_colors.get(name).copied(),
            ..Row::new("Group color \u{203a}", Act::Open(Page::Colors)).apart()
        },
        Row::new("Rename group\u{2026}", Act::Open(Page::Name)),
        Row::send(
            "Ungroup repositories",
            RepoTabsEvent::SetGroup {
                ids: ids.clone(),
                group: None,
            },
        ),
    ];
    if !loose.is_empty() {
        rows.push(Row::send(
            format!("Add {} without a group", count_of(loose.len(), "tab")),
            RepoTabsEvent::SetGroup {
                ids: loose,
                group: Some(group),
            },
        ));
    }
    // How many go is in the row: closing a group is one press.
    let gone = format!("Close group ({})", count_of(ids.len(), "tab"));
    rows.push(Row::send(gone, close(ids, None)).apart());
    if !others.is_empty() {
        let gone = format!("Close other groups ({})", count_of(others.len(), "tab"));
        rows.push(Row::send(gone, close(others, None)));
    }
    rows
}

/// The rows of one page of the menu on `key`.
pub(super) fn rows(state: &StripState, key: &ItemKey, page: Page) -> Vec<Row> {
    let ids = state.tabs_under(key);
    let first = ids.first();
    let tab = first.and_then(|id| state.tabs.iter().find(|tab| tab.id == *id));
    match (page, key) {
        (Page::Actions, ItemKey::Tab(id)) => tab_rows(state, id),
        (Page::Actions, ItemKey::Stack(key)) => stack_rows(state, key),
        (Page::Actions, ItemKey::Group(name)) => group_rows(state, name),
        (Page::Name, _) => Vec::new(),
        (Page::Groups, _) => {
            let current = tab.and_then(|tab| tab.group.as_deref());
            let mut rows: Vec<Row> = state
                .groups()
                .into_iter()
                .map(|group| {
                    let checked = current == Some(group.as_str());
                    let color = state.group_colors.get(&group).copied();
                    let event = RepoTabsEvent::SetGroup {
                        ids: ids.clone(),
                        group: Some(group.clone()),
                    };
                    Row {
                        color,
                        ..Row::send(group, event).checked(checked)
                    }
                })
                .collect();
            rows.push(Row::new("New group\u{2026}", Act::Open(Page::Name)).apart());
            rows
        }
        (Page::Colors, _) => {
            let (current, set): (_, Box<dyn Fn(Option<TabColor>) -> RepoTabsEvent>) = match key {
                ItemKey::Group(name) => (
                    state.group_colors.get(name).copied(),
                    Box::new(|color| RepoTabsEvent::SetGroupColor {
                        group: name.clone(),
                        color,
                    }),
                ),
                ItemKey::Tab(id) | ItemKey::Stack(id) => (
                    tab.and_then(|tab| tab.color),
                    Box::new(|color| RepoTabsEvent::SetColor {
                        id: id.clone(),
                        color,
                    }),
                ),
            };
            let none = Row::send("No color", set(None)).checked(current.is_none());
            let colors = TabColor::ALL.into_iter().map(|color| Row {
                color: Some(color),
                ..Row::send(color.label(), set(Some(color))).checked(current == Some(color))
            });
            std::iter::once(none).chain(colors).collect()
        }
    }
}

/// An open menu.
pub(super) struct TabMenu {
    pub on: ItemKey,
    pub page: Page,
    at: Point<Pixels>,
    row: usize,
    focus: FocusHandle,
    scroll: ScrollHandle,
    name: Entity<FilterInput>,
    _blur: Subscription,
}

impl TabMenu {
    /// The next row that can be chosen, from `from` on, wrapping.
    fn row_from(rows: &[Row], from: usize, back: bool) -> usize {
        let count = rows.len();
        let step = |by: usize| {
            if back {
                (from + count - by) % count
            } else {
                (from + by) % count
            }
        };
        let found = (0..count).map(step).find(|at| rows[*at].act.is_some());
        found.unwrap_or(0)
    }
}

impl RepoTabsView {
    pub(super) fn open_tab_menu(
        &mut self,
        on: ItemKey,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.close_menu(window, cx);
        let focus = cx.focus_handle();
        // Focus that leaves for the page behind takes the menu with it.
        let blur = cx.on_focus_out(&focus, window, |this, _, _, cx| {
            this.tab_menu = None;
            cx.notify();
        });
        window.focus(&focus, cx);
        self.tab_menu = Some(TabMenu {
            on,
            page: Page::Actions,
            at,
            row: 0,
            focus,
            scroll: ScrollHandle::new(),
            name: cx.new(|cx| FilterInput::new("Group name", cx)),
            _blur: blur,
        });
        cx.notify();
    }

    pub(super) fn close_tab_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab_menu.take().is_some() {
            window.focus(&self.focus, cx);
            cx.notify();
        }
    }

    fn show_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.tab_menu else {
            return;
        };
        menu.page = page;
        menu.scroll = ScrollHandle::new();
        let rows = rows(&self.state, &menu.on, page);
        menu.row = rows.iter().position(|row| row.checked).unwrap_or(0);
        if page == Page::Name {
            let old = match &menu.on {
                ItemKey::Group(name) => name.clone(),
                _ => String::new(),
            };
            menu.name.update(cx, |name, cx| name.set_text(&old, cx));
            window.focus(&menu.name.focus_handle(cx), cx);
        } else {
            window.focus(&menu.focus, cx);
        }
        cx.notify();
    }

    fn act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        match act {
            Act::Open(page) => return self.show_page(page, window, cx),
            Act::Copy(text) => cx.write_to_clipboard(ClipboardItem::new_string(text)),
            Act::Send(event) => cx.emit(event),
        }
        self.close_tab_menu(window, cx);
    }

    /// Makes the group that was typed, or renames the one the menu is on.
    fn accept_name(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = &self.tab_menu else {
            return;
        };
        let Some(name) = super::model::group_name(menu.name.read(cx).text()) else {
            return;
        };
        let event = match &menu.on {
            ItemKey::Group(from) => RepoTabsEvent::RenameGroup {
                from: from.clone(),
                to: name,
            },
            key => RepoTabsEvent::SetGroup {
                ids: self.state.tabs_under(key),
                group: Some(name),
            },
        };
        self.act(Act::Send(event), window, cx);
    }

    fn run_tab_menu(&mut self, command: &MenuCommand, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = &mut self.tab_menu else {
            return;
        };
        if *command == MenuCommand::Dismiss || *command == MenuCommand::Back {
            // Out of a page first, then out of the menu.
            if menu.page != Page::Actions {
                return self.show_page(Page::Actions, window, cx);
            }
            if *command == MenuCommand::Dismiss {
                self.close_tab_menu(window, cx);
            }
            return;
        }
        if menu.page == Page::Name {
            if *command == MenuCommand::Choose {
                self.accept_name(window, cx);
            }
            return;
        }
        let rows = rows(&self.state, &menu.on, menu.page);
        if rows.is_empty() {
            return self.close_tab_menu(window, cx);
        }
        let last = rows.len() - 1;
        let at = menu.row.min(last);
        menu.row = match command {
            MenuCommand::Next => TabMenu::row_from(&rows, (at + 1) % rows.len(), false),
            MenuCommand::Previous => TabMenu::row_from(&rows, (at + last) % rows.len(), true),
            MenuCommand::First => TabMenu::row_from(&rows, 0, false),
            MenuCommand::Last => TabMenu::row_from(&rows, last, true),
            MenuCommand::Into => match &rows[at].act {
                Some(Act::Open(page)) => return self.show_page(*page, window, cx),
                _ => return,
            },
            MenuCommand::Choose | MenuCommand::Dismiss | MenuCommand::Back => {
                if let Some(act) = rows[at].act.clone() {
                    self.act(act, window, cx);
                }
                return;
            }
        };
        menu.scroll.scroll_to_item(menu.row);
        cx.notify();
    }

    pub(super) fn render_tab_menu(
        &self,
        palette: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let menu = self.tab_menu.as_ref()?;
        let rows = rows(&self.state, &menu.on, menu.page);
        let is_name = menu.page == Page::Name;
        if rows.is_empty() && !is_name {
            return None;
        }
        let hover = palette.hover;
        let drawn = rows.into_iter().enumerate().map(|(at, row)| {
            let act = row.act.clone();
            let mut label = row.label.clone();
            if row.checked {
                label.push_str(", selected");
            }
            div()
                .id(("repo-menu-row", at))
                .debug_selector(move || format!("repo-menu-row-{at}"))
                .role(Role::MenuItem)
                .aria_label(label)
                .when(at == menu.row, |this| {
                    this.aria_active_descendant().bg(palette.selection)
                })
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .py(px(4.))
                .when(row.apart, |this| {
                    this.mt(px(3.)).border_t_1().border_color(palette.border)
                })
                .map(|this| match act {
                    None => this.opacity(0.4),
                    Some(act) => this
                        .cursor_pointer()
                        .hover(move |style| style.bg(hover))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.act(act.clone(), window, cx);
                        })),
                })
                .children(
                    row.color
                        .map(|color| div().size(px(10.)).rounded_full().bg(rgb(color.ink()))),
                )
                .child(div().flex_1().min_w_0().truncate().child(row.label))
                .when(row.checked, |this| this.child("\u{2713}"))
        });
        let list = div()
            .id("repo-menu")
            .debug_selector(|| "repo-menu".to_string())
            .key_context(if is_name {
                "RepoTabsName"
            } else {
                "RepoTabsMenu"
            })
            .track_focus(&menu.focus)
            .role(Role::Menu)
            .aria_label("Actions")
            .on_action(cx.listener(Self::run_tab_menu))
            .occlude()
            .on_mouse_down_out(cx.listener(|this, _: &MouseDownEvent, window, cx| {
                this.close_tab_menu(window, cx);
            }))
            .w(WIDTH)
            .max_h(MAX_HEIGHT)
            .overflow_y_scroll()
            .track_scroll(&menu.scroll)
            .flex()
            .flex_col()
            .p(px(4.))
            .rounded(px(8.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.surface)
            .shadow_lg()
            .children(drawn)
            .when(is_name, |this| this.child(menu.name.clone()));
        Some(
            deferred(
                anchored()
                    .position(menu.at)
                    .snap_to_window_with_margin(px(8.))
                    .child(list),
            )
            .into_any_element(),
        )
    }
}
