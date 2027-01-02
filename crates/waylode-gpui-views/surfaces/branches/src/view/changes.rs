// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The staged and changed files, and the filter over both.

use std::ops::Range;

use gpui::{
    actions, div, prelude::*, px, uniform_list, AnyElement, App, ClickEvent, Context, Entity,
    FocusHandle, Focusable, FontWeight, MouseButton, MouseDownEvent, Pixels, Point, Role,
    ScrollStrategy, Subscription, UniformListScrollHandle, Window,
};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{
    button, caption, disclosure, icon_button, link, row_id, tip, Tone,
};
use waylode_gpui_views::kit::{
    bind, Destination, Icon, MenuEntry, TextField, TextFieldEvent, Theme, ToastKind,
};

use super::hands::Hands;
use super::parts::{churn, disabled_button, remark, OpenMenu};
use super::repo::Switched;
use crate::model::files::{self, has_unstaged, ignore_rules, is_untracked, split_path};
use crate::model::layout::Closed;
use crate::model::text::failure;
use crate::wire::{FileStatus, IndexAction};

actions!(
    waylode_change_list,
    [Up, Down, First, Last, Open, Move, ShowMenu, ClearFilter]
);

const LIST: &str = "ChangeList";
const PANE: &str = "ChangePane";

pub(super) fn bind_keys(cx: &mut App) {
    bind(
        cx,
        LIST,
        vec![
            ("up", Box::new(Up)),
            ("down", Box::new(Down)),
            ("home", Box::new(First)),
            ("end", Box::new(Last)),
            ("enter", Box::new(Open)),
            ("space", Box::new(Move)),
            ("shift-f10", Box::new(ShowMenu)),
            ("menu", Box::new(ShowMenu)),
        ],
    );
    bind(cx, PANE, vec![("escape", Box::new(ClearFilter))]);
}

const ROW: f32 = 30.;
const MOST_ROWS: usize = 14;

#[derive(Clone)]
enum Act {
    Move(FileStatus, IndexAction),
    Discard(String),
    Ignore(String),
}

/// One of the two lists. The index of the other one is `1 - index`.
struct Side {
    files: Vec<FileStatus>,
    /// The files the filter leaves.
    shown: Vec<FileStatus>,
    cursor: usize,
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
}

const STAGED: usize = 0;
const UNSTAGED: usize = 1;

pub struct Changes {
    hands: Hands,
    filter: Entity<TextField>,
    sides: [Side; 2],
    closed: Closed,
    menu: OpenMenu<Act>,
    _watch: Vec<Subscription>,
}

impl Focusable for Changes {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.focus_handle(cx)
    }
}

impl Changes {
    pub fn new(hands: Hands, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            TextField::new("file-filter", "Filter files", cx).placeholder("Filter files…")
        });
        let closed = Closed::load(&**hands.repo.read(cx).prefs());
        let watch = vec![
            cx.observe(&hands.repo, |this, _, cx| this.rebuild(cx)),
            cx.subscribe(&hands.repo, |this, _, _: &Switched, cx| {
                this.menu.close();
                for side in &mut this.sides {
                    side.cursor = 0;
                    side.scroll.scroll_to_item(0, ScrollStrategy::Top);
                }
                this.filter.update(cx, |filter, cx| filter.set_text("", cx));
                this.rebuild(cx);
            }),
            cx.subscribe(&filter, |this, _, event: &TextFieldEvent, cx| {
                if matches!(event, TextFieldEvent::Changed) {
                    this.rebuild(cx);
                }
            }),
        ];
        let side = |cx: &mut Context<Self>| Side {
            files: Vec::new(),
            shown: Vec::new(),
            cursor: 0,
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
        };
        let mut this = Self {
            sides: [side(cx), side(cx)],
            hands,
            filter,
            closed,
            menu: OpenMenu::default(),
            _watch: watch,
        };
        this.rebuild(cx);
        this
    }

    fn query(&self, cx: &App) -> String {
        self.filter.read(cx).text().trim().to_lowercase()
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        let all = self.hands.repo.read(cx).status_list();
        let takes = [
            (|file| file.is_staged) as fn(&FileStatus) -> bool,
            has_unstaged,
        ];
        for (side, takes) in self.sides.iter_mut().zip(takes) {
            side.files = all.iter().filter(|file| takes(file)).cloned().collect();
            side.shown = side
                .files
                .iter()
                .filter(|file| file.path.to_lowercase().contains(&query))
                .cloned()
                .collect();
            side.cursor = side.cursor.min(side.shown.len().saturating_sub(1));
        }
        cx.notify();
    }

    fn is_closed(&self, side: usize) -> bool {
        if side == STAGED {
            self.closed.staged
        } else {
            self.closed.unstaged
        }
    }

    fn toggle(&mut self, side: usize, cx: &mut Context<Self>) {
        let closed = if side == STAGED {
            &mut self.closed.staged
        } else {
            &mut self.closed.unstaged
        };
        *closed = !*closed;
        let saved = self.closed.save(&**self.hands.repo.read(cx).prefs());
        if let Err(why) = saved {
            let text = failure("save", "the sidebar layout", &why);
            self.hands.say(ToastKind::Error, text, cx);
        }
        cx.notify();
    }

    fn move_all(&self, side: usize, window: &mut Window, cx: &mut App) {
        let (list, action) = (self.sides[side].shown.clone(), moves(side));
        self.hands.run(window, cx, async move |hands, cx| {
            hands.move_files(list, action, cx).await;
        });
    }

    fn move_one(&self, file: FileStatus, action: IndexAction, window: &mut Window, cx: &mut App) {
        self.hands.run(window, cx, async move |hands, cx| {
            hands.move_file(file, action, cx).await;
        });
    }

    fn open_diff(&self, path: String, staged: bool, cx: &mut App) {
        if let Some(repo) = self.hands.repo.read(cx).path().map(Into::into) {
            let to = Destination::Diff {
                repo,
                commit: None,
                path: Some(path),
                staged,
            };
            self.hands.go(to, cx);
        }
    }

    fn open_menu(
        &mut self,
        side: usize,
        row: usize,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(file) = self.sides[side].shown.get(row).cloned() else {
            return;
        };
        self.sides[side].cursor = row;
        window.focus(&self.sides[side].focus, cx);
        let untracked = is_untracked(&file.status_code);
        let path = file.path.clone();
        let (label, shape) = if side == STAGED {
            ("Unstage file", Icon::Minus)
        } else {
            ("Stage file", Icon::Plus)
        };
        let mut entries = vec![MenuEntry::new(label, Act::Move(file, moves(side))).icon(shape)];
        if side == UNSTAGED {
            let label = if untracked {
                "Delete new file…"
            } else {
                "Discard changes…"
            };
            entries.push(
                MenuEntry::new(label, Act::Discard(path.clone()))
                    .icon(Icon::Trash2)
                    .danger(),
            );
            if untracked {
                for (at, rule) in ignore_rules(&path).into_iter().enumerate() {
                    let entry =
                        MenuEntry::new(rule.label, Act::Ignore(rule.pattern)).icon(Icon::EyeOff);
                    entries.push(if at == 0 { entry.apart() } else { entry });
                }
            }
        }
        self.menu.open(
            (format!("Actions for {path}"), entries),
            at,
            window,
            cx,
            |this| &mut this.menu,
            |this, act, window, cx| match act {
                Act::Move(file, action) => this.move_one(file, action, window, cx),
                Act::Discard(path) => {
                    this.hands.run(window, cx, async move |hands, cx| {
                        hands.discard(path, cx).await;
                    });
                }
                Act::Ignore(pattern) => {
                    this.hands.run(window, cx, async move |hands, cx| {
                        hands.ignore(pattern, cx).await;
                    });
                }
            },
        );
    }

    fn go(&mut self, side: usize, to: usize, cx: &mut Context<Self>) {
        let side = &mut self.sides[side];
        side.cursor = to.min(side.shown.len().saturating_sub(1));
        side.scroll
            .scroll_to_item(side.cursor, ScrollStrategy::Nearest);
        cx.notify();
    }

    fn row(
        &self,
        side: usize,
        at: usize,
        focused: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(file) = self.sides[side].shown.get(at) else {
            return div().into_any_element();
        };
        let (dir, name) = split_path(&file.path);
        let staged = side == STAGED;
        let (added, removed) = files::churn(file, staged);
        let (verb, shape) = if staged {
            ("Unstage", Icon::Minus)
        } else {
            ("Stage", Icon::Plus)
        };
        let on = focused && self.sides[side].cursor == at;
        let prefix = ["staged", "change"][side];
        let id = row_id(&format!("{prefix}-row"), at);
        let (path, moved, over) = (file.path.clone(), file.clone(), theme.hover);
        let code = file.status_code.trim().to_string();
        let mut hint = file.path.clone();
        if let Some(old) = &file.old_path {
            hint.push_str(&format!("\nRenamed from {old}"));
        }
        for warning in &file.warnings {
            hint.push_str(&format!("\n{warning}"));
        }
        let code_ink = if file.is_conflicted || !file.warnings.is_empty() {
            theme.warn
        } else {
            theme.muted
        };
        let selector = id.to_string();
        div()
            .id(id)
            .debug_selector(move || selector)
            .role(Role::ListItem)
            .aria_label(if file.is_conflicted {
                format!("{}, conflicted", file.path)
            } else {
                file.path.clone()
            })
            .w_full()
            .h(px(ROW))
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(6.))
            .rounded(px(6.))
            .border_1()
            .border_color(if on {
                theme.accent.opacity(0.6)
            } else {
                gpui::transparent_black()
            })
            .cursor_pointer()
            .hover(move |style| style.bg(over))
            .tooltip(tip(hint))
            .child(
                div()
                    .flex_none()
                    .w(px(18.))
                    .text_size(TEXT_META)
                    .font_family(CODE_FONT)
                    .text_color(code_ink)
                    .child(code),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .text_size(TEXT_META)
                    .font_family(CODE_FONT)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_color(theme.muted)
                            .child(dir),
                    )
                    .child(
                        div()
                            .flex_none()
                            .max_w_full()
                            .truncate()
                            .when(file.is_conflicted, |this| {
                                this.text_color(theme.warn)
                                    .font_weight(FontWeight::SEMIBOLD)
                            })
                            .child(name),
                    ),
            )
            .children(churn(added, removed, theme))
            .child(
                icon_button(
                    row_id(&format!("{prefix}-move"), at),
                    shape,
                    format!("{verb} {}", file.path),
                    theme,
                )
                .tab_stop(false)
                .on_click(cx.listener(move |this, _, window, cx| {
                    cx.stop_propagation();
                    this.move_one(moved.clone(), moves(side), window, cx);
                })),
            )
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.open_menu(side, at, event.position, window, cx);
                }),
            )
            .on_click(cx.listener(move |this, _: &ClickEvent, _, cx| {
                this.sides[side].cursor = at;
                this.open_diff(path.clone(), staged, cx);
                cx.notify();
            }))
            .into_any_element()
    }

    /// What stands in for a list without files.
    fn nothing(&self, side: usize, theme: &Theme, cx: &App) -> AnyElement {
        let repo = self.hands.repo.read(cx);
        let prefix = ["staged", "change"][side];
        let retry = |label| {
            let hands = self.hands.clone();
            button(format!("{prefix}-retry"), label, Tone::Neutral, theme)
                .on_click(move |_, _, cx| hands.repo.update(cx, |repo, cx| repo.refresh(cx)))
        };
        if repo.statuses.is_loading() && repo.statuses.value().is_none() {
            return caption("Loading status…", theme)
                .id(format!("{prefix}-loading"))
                .role(Role::Status)
                .into_any_element();
        }
        if repo.statuses.error().is_some() {
            let (text, label) = if repo.statuses.value().is_some() {
                ("Status stale", "Refresh")
            } else {
                ("Status unavailable", "Try again")
            };
            return div()
                .id(format!("{prefix}-failed"))
                .debug_selector(move || format!("{prefix}-failed"))
                .role(Role::Alert)
                .flex()
                .items_center()
                .gap(px(6.))
                .child(remark(Icon::AlertTriangle, text, Tone::Warn, theme))
                .child(retry(label))
                .into_any_element();
        }
        let typed = self.filter.read(cx).text();
        let text = if !typed.trim().is_empty() {
            format!("No matches for '{}'", typed.trim())
        } else if side == STAGED {
            "No staged changes".into()
        } else {
            "Working tree clean".into()
        };
        caption(text, theme)
            .id(format!("{prefix}-empty"))
            .debug_selector(move || format!("{prefix}-empty"))
            .px(px(8.))
            .into_any_element()
    }

    fn side(
        &self,
        side: usize,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let list = &self.sides[side];
        let (all, shown) = (list.files.len(), list.shown.len());
        let filtering = !self.query(cx).is_empty();
        let prefix = ["staged", "change"][side];
        let title = ["Staged Changes", "Changes"][side];
        let verb = ["unstage", "stage"][side];
        let closed = self.is_closed(side);
        let count = if filtering {
            format!("{title} ({shown} of {all})")
        } else {
            format!("{title} ({all})")
        };
        let batch = (!closed && all > 0).then(|| {
            let id = format!("{prefix}-all");
            let label = if filtering {
                format!("{verb} {shown} matching")
            } else {
                format!("{verb} all")
            };
            if shown == 0 {
                let why = "No file matches the filter.";
                return disabled_button(id, label, why, theme);
            }
            let big = ["Unstage", "Stage"][side];
            let hint = if filtering {
                let files = if shown == 1 {
                    "file that matches"
                } else {
                    "files that match"
                };
                format!("{big} the {shown} {files} the filter")
            } else {
                format!("{big} all files")
            };
            link(id, label, theme)
                .tooltip(tip(hint))
                .on_click(cx.listener(move |this, _, window, cx| this.move_all(side, window, cx)))
        });
        let body = (!closed).then(|| {
            if shown == 0 {
                return self.nothing(side, theme, cx);
            }
            let focused = list.focus.is_focused(window);
            let ring = theme.accent;
            div()
                .id(format!("{prefix}-list"))
                .debug_selector(move || format!("{prefix}-list"))
                .key_context(LIST)
                .track_focus(&list.focus)
                .tab_stop(true)
                .role(Role::List)
                .aria_label(["Staged changes", "Unstaged changes"][side])
                .h(px(shown.min(MOST_ROWS) as f32 * ROW + 2.))
                .rounded(px(6.))
                .border_1()
                .border_color(gpui::transparent_black())
                .focus_visible(move |style| style.border_color(ring))
                .on_action(cx.listener(move |this, _: &Up, _, cx| {
                    let to = this.sides[side].cursor.saturating_sub(1);
                    this.go(side, to, cx);
                }))
                .on_action(cx.listener(move |this, _: &Down, _, cx| {
                    let to = this.sides[side].cursor + 1;
                    this.go(side, to, cx);
                }))
                .on_action(cx.listener(move |this, _: &First, _, cx| this.go(side, 0, cx)))
                .on_action(cx.listener(move |this, _: &Last, _, cx| this.go(side, usize::MAX, cx)))
                .on_action(cx.listener(move |this, _: &Open, _, cx| {
                    let list = &this.sides[side];
                    if let Some(file) = list.shown.get(list.cursor) {
                        this.open_diff(file.path.clone(), side == STAGED, cx);
                    }
                }))
                .on_action(cx.listener(move |this, _: &Move, window, cx| {
                    let list = &this.sides[side];
                    if let Some(file) = list.shown.get(list.cursor).cloned() {
                        this.move_one(file, moves(side), window, cx);
                    }
                }))
                .on_action(cx.listener(move |this, _: &ShowMenu, window, cx| {
                    let list = &this.sides[side];
                    let row = list.cursor;
                    let state = list.scroll.0.borrow();
                    let top = state.base_handle.bounds().origin + state.base_handle.offset();
                    drop(state);
                    let at = top + gpui::point(px(24.), px((row + 1) as f32 * ROW));
                    this.open_menu(side, row, at, window, cx);
                }))
                .child(
                    uniform_list(
                        format!("{prefix}-rows"),
                        shown,
                        cx.processor(move |this, range: Range<usize>, window, cx| {
                            let theme = Theme::of(window, cx);
                            range
                                .map(|at| this.row(side, at, focused, &theme, cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&list.scroll)
                    .size_full(),
                )
                .into_any_element()
        });
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(2.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .child(
                        disclosure(format!("{prefix}-toggle"), count, !closed, theme)
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(side, cx))),
                    )
                    .children(batch),
            )
            .children(body)
            .into_any_element()
    }
}

fn moves(side: usize) -> IndexAction {
    if side == STAGED {
        IndexAction::Unstage
    } else {
        IndexAction::Stage
    }
}

impl Render for Changes {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let clear = (!self.filter.read(cx).is_empty()).then(|| {
            icon_button("file-filter-clear", Icon::X, "Clear file filter", &theme).on_click(
                cx.listener(|this, _, _, cx| {
                    this.filter.update(cx, |filter, cx| filter.set_text("", cx));
                    this.rebuild(cx);
                }),
            )
        });
        div()
            .id("changes")
            .key_context(PANE)
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(6.))
            .on_action(cx.listener(|this, _: &ClearFilter, _, cx| {
                if this.filter.read(cx).is_empty() {
                    cx.propagate();
                } else {
                    this.filter.update(cx, |filter, cx| filter.set_text("", cx));
                    this.rebuild(cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(div().flex_1().min_w_0().child(self.filter.clone()))
                    .children(clear),
            )
            .child(self.side(STAGED, &theme, window, cx))
            .child(self.side(UNSTAGED, &theme, window, cx))
            .children(self.menu.draw())
    }
}
