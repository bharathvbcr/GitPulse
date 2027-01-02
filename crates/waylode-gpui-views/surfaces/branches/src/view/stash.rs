// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Setting changes aside, and the stashes that hold them.

use std::collections::BTreeSet;
use std::ops::Range;

use gpui::{
    actions, div, list, prelude::*, px, uniform_list, AnyElement, App, ClickEvent, Context, Entity,
    FocusHandle, Focusable, ListAlignment, ListState, MouseButton, MouseDownEvent, Pixels, Point,
    Role, Subscription, Window,
};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{
    button, caption, checkbox, code, empty, failure, icon_button, loading, notice, row_id, tip,
    Tone,
};
use waylode_gpui_views::kit::{
    bind, DialogAnswer, DialogSpec, Icon, Load, MenuEntry, TextField, TextFieldEvent, Theme,
};

use super::desk::HistoryRequest;
use super::hands::Hands;
use super::parts::{disabled_button, labelled, remark, OpenMenu};
use super::repo::Switched;
use crate::model::stash::{
    backup_title, key, removal_line, subtitle, title, BACKUPS_STAY, BACKUP_REFS, PICKER_MAX,
};
use crate::wire::{DiffPayload, StashAction, StashBackups, StashEntry, StashSaveOptions};

actions!(
    waylode_stash_list,
    [Up, Down, First, Last, ShowMenu, Preview]
);

const LIST: &str = "StashList";

pub(super) fn bind_keys(cx: &mut App) {
    bind(
        cx,
        LIST,
        vec![
            ("up", Box::new(Up)),
            ("down", Box::new(Down)),
            ("home", Box::new(First)),
            ("end", Box::new(Last)),
            ("enter", Box::new(ShowMenu)),
            ("shift-f10", Box::new(ShowMenu)),
            ("menu", Box::new(ShowMenu)),
            ("space", Box::new(Preview)),
        ],
    );
}

#[derive(Clone)]
enum Act {
    Preview(StashEntry),
    Open(String),
    Do(StashEntry, StashAction),
    BringBack(String),
}

/// A line of the list.
#[derive(Clone, PartialEq)]
enum Row {
    Entry(usize),
    BackupsHead,
    Backup(usize),
    BackupsCut,
}

struct Shown {
    key: String,
    title: String,
    oid: String,
    diff: Load<DiffPayload>,
    lines: Vec<String>,
}

pub struct StashView {
    hands: Hands,
    focus: FocusHandle,
    message: Entity<TextField>,
    untracked: bool,
    keep_index: bool,
    staged_only: bool,
    selected_only: bool,
    picked: BTreeSet<String>,
    restore_index: bool,
    backups: Load<StashBackups>,
    backups_turn: Turn,
    rows: Vec<Row>,
    keys: Vec<String>,
    state: ListState,
    cursor: usize,
    menu: OpenMenu<Act>,
    shown: Option<Shown>,
    shown_turn: Turn,
    was_busy: bool,
    _watch: Vec<Subscription>,
}

impl Focusable for StashView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl StashView {
    pub fn new(hands: Hands, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let message = cx.new(|cx| {
            TextField::new("stash-message", "Stash message", cx)
                .placeholder("What are you setting aside?")
        });
        let watch = vec![
            cx.observe(&hands.repo, |this, repo, cx| {
                let busy = repo.read(cx).is_busy();
                if this.was_busy && !busy {
                    this.load_backups(cx);
                }
                this.was_busy = busy;
                this.rebuild(cx);
            }),
            cx.subscribe(&hands.repo, |this, _, _: &Switched, cx| {
                this.message.update(cx, |field, cx| field.set_text("", cx));
                this.untracked = true;
                this.keep_index = false;
                this.staged_only = false;
                this.selected_only = false;
                this.picked.clear();
                this.restore_index = false;
                this.backups = Load::default();
                this.cursor = 0;
                this.menu.close();
                this.shown = None;
                this.load_backups(cx);
                this.rebuild(cx);
            }),
            cx.subscribe_in(&message, window, |this, _, event, window, cx| {
                if matches!(event, TextFieldEvent::Submitted) {
                    this.save(window, cx);
                }
            }),
        ];
        let mut this = Self {
            hands,
            focus: cx.focus_handle(),
            message,
            untracked: true,
            keep_index: false,
            staged_only: false,
            selected_only: false,
            picked: BTreeSet::new(),
            restore_index: false,
            backups: Load::default(),
            backups_turn: Turn::default(),
            rows: Vec::new(),
            keys: Vec::new(),
            state: ListState::new(0, ListAlignment::Top, px(200.)),
            cursor: 0,
            menu: OpenMenu::default(),
            shown: None,
            shown_turn: Turn::default(),
            was_busy: false,
            _watch: watch,
        };
        this.load_backups(cx);
        this.rebuild(cx);
        this
    }

    fn load_backups(&mut self, cx: &mut Context<Self>) {
        let turn = self.backups_turn.next();
        if self.hands.repo.read(cx).path().is_none() {
            return;
        }
        self.backups.start();
        let ask = self
            .hands
            .repo
            .update(cx, |repo, cx| repo.ask(|b, r| b.stash_backups(r), cx));
        cx.spawn(async move |this, cx| {
            let answer = ask.await;
            // An error here means that the view is gone.
            let _ = this.update(cx, |this, cx| {
                if this.backups_turn.is_current(turn) {
                    this.backups.finish(answer);
                    this.rebuild(cx);
                }
            });
        })
        .detach();
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let entries = self.hands.repo.read(cx).stash_entries();
        let mut rows: Vec<Row> = (0..entries.len()).map(Row::Entry).collect();
        let mut keys: Vec<String> = entries.iter().map(key).collect();
        if let Some(all) = self.backups.value() {
            if !all.backups.is_empty() {
                rows.push(Row::BackupsHead);
                keys.push("backups".into());
            }
            for (at, backup) in all.backups.iter().enumerate() {
                rows.push(Row::Backup(at));
                keys.push(format!("{}:{}", backup.reference, backup.missing));
            }
            if all.truncated {
                rows.push(Row::BackupsCut);
                keys.push("cut".into());
            }
        }
        // A stash that is gone has nothing left to show.
        self.shown = self
            .shown
            .take()
            .filter(|shown| entries.iter().any(|entry| entry.oid == shown.oid));
        if keys != self.keys {
            let top = self.state.logical_scroll_top();
            self.state.reset(rows.len());
            self.state.scroll_to(top);
            self.cursor = self.cursor.min(rows.len().saturating_sub(1));
            self.keys = keys;
            self.rows = rows;
        }
        cx.notify();
    }

    fn changed<'a>(&self, cx: &'a App) -> Vec<&'a str> {
        let files = self.hands.repo.read(cx).status_list();
        files.iter().map(|file| file.path.as_str()).collect()
    }

    /// Why nothing can be stashed now.
    fn blocked(&self, cx: &App) -> Option<&'static str> {
        let repo = self.hands.repo.read(cx);
        let only_picked = self.selected_only && !self.staged_only;
        if repo.is_busy() {
            Some("Something is running.")
        } else if repo.is_bare() {
            Some("A bare repository has no changes to stash.")
        } else if repo.status_list().is_empty() {
            Some("There are no changes to stash.")
        } else if only_picked
            && !self
                .changed(cx)
                .iter()
                .any(|path| self.picked.contains(*path))
        {
            Some("Tick at least one file to stash, or stash the whole working tree.")
        } else {
            None
        }
    }

    fn save(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.blocked(cx).is_some() {
            return;
        }
        let changed = self.changed(cx);
        let paths = if self.selected_only {
            let picked = changed.iter().filter(|path| self.picked.contains(**path));
            picked.map(|path| path.to_string()).collect()
        } else {
            Vec::new()
        };
        let options = if self.staged_only {
            StashSaveOptions {
                staged_only: true,
                ..Default::default()
            }
        } else {
            StashSaveOptions {
                include_untracked: self.untracked,
                keep_index: self.keep_index,
                paths,
                staged_only: false,
            }
        };
        let text = self.message.read(cx).text();
        let message = Some(text.trim().to_string()).filter(|text| !text.is_empty());
        let view = cx.entity();
        self.hands.run(window, cx, async move |hands, cx| {
            if hands.save_stash(message, options, cx).await {
                view.update(cx, |this, cx| {
                    this.picked.clear();
                    if this.message.read(cx).text() == text {
                        this.message.update(cx, |field, cx| field.set_text("", cx));
                    }
                    cx.notify();
                });
            }
        });
    }

    fn preview(&mut self, entry: &StashEntry, cx: &mut Context<Self>) {
        let turn = self.shown_turn.next();
        let id = key(entry);
        cx.notify();
        if self.shown.take().is_some_and(|shown| shown.key == id) {
            return;
        }
        let mut diff = Load::default();
        diff.start();
        self.shown = Some(Shown {
            key: id,
            title: title(entry).to_string(),
            oid: entry.oid.clone(),
            diff,
            lines: Vec::new(),
        });
        let oid = entry.oid.clone();
        let ask = self.hands.repo.update(cx, |repo, cx| {
            repo.ask(move |b, r| b.stash_show(r, &oid), cx)
        });
        cx.spawn(async move |this, cx| {
            let answer = ask.await;
            // An error here means that the view is gone.
            let _ = this.update(cx, |this, cx| {
                if let Some(shown) = this
                    .shown
                    .as_mut()
                    .filter(|_| this.shown_turn.is_current(turn))
                {
                    if let Ok(diff) = &answer {
                        shown.lines = diff.text.lines().map(str::to_string).collect();
                    }
                    shown.diff.finish(answer);
                    cx.notify();
                }
            });
        })
        .detach();
    }

    fn act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        match act {
            Act::Preview(entry) => self.preview(&entry, cx),
            Act::Open(oid) => self.hands.history(HistoryRequest::Stash { oid }, cx),
            Act::Do(entry, StashAction::Branch) => {
                let spec = DialogSpec::text(
                    "Create a branch from this stash",
                    "New branch name",
                    "",
                    "Create",
                )
                .message(format!(
                    "{}\n\n{}",
                    title(&entry),
                    StashAction::Branch.consequence()
                ))
                .validate(|text| {
                    text.trim()
                        .is_empty()
                        .then(|| "Enter a branch name.".to_string())
                });
                self.hands.run(window, cx, async move |hands, cx| {
                    if let DialogAnswer::Confirmed(Some(name)) = hands.ask(spec, cx).await {
                        let name = Some(name.trim().to_string());
                        hands
                            .act_on_stash(entry, StashAction::Branch, false, name, cx)
                            .await;
                    }
                });
            }
            Act::Do(entry, action) => {
                let index = self.restore_index;
                self.hands.run(window, cx, async move |hands, cx| {
                    hands.act_on_stash(entry, action, index, None, cx).await;
                });
            }
            Act::BringBack(reference) => {
                self.hands.run(window, cx, async move |hands, cx| {
                    hands.bring_back(reference, cx).await;
                });
            }
        }
    }

    fn entry(&self, at: usize, cx: &App) -> Option<StashEntry> {
        match self.rows.get(at)? {
            Row::Entry(at) => self.hands.repo.read(cx).stash_entries().get(*at).cloned(),
            _ => None,
        }
    }

    fn open_menu(
        &mut self,
        row: usize,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.cursor = row;
        let busy = self.hands.repo.read(cx).is_busy();
        let does = |label: &'static str, act: Act| {
            if busy {
                MenuEntry::unavailable(label, "Something is running.")
            } else {
                MenuEntry::new(label, act)
            }
        };
        let entries = match self.rows.get(row) {
            Some(Row::Entry(_)) => {
                let Some(entry) = self.entry(row, cx) else {
                    return;
                };
                let shown = self.shown.as_ref().is_some_and(|s| s.key == key(&entry));
                let preview = if shown { "Close preview" } else { "Preview" };
                let act = |action: StashAction| {
                    does(action.label(), Act::Do(entry.clone(), action)).hint(match action {
                        StashAction::Pop => "git stash pop",
                        StashAction::Drop => "git stash drop",
                        StashAction::Branch => "git stash branch",
                        StashAction::Apply => "git stash apply",
                    })
                };
                vec![
                    MenuEntry::new(preview, Act::Preview(entry.clone())).icon(Icon::Eye),
                    MenuEntry::new("Open in Diff", Act::Open(entry.oid.clone()))
                        .icon(Icon::FileDiff),
                    act(StashAction::Apply).apart(),
                    act(StashAction::Pop),
                    act(StashAction::Branch),
                    act(StashAction::Drop).danger().apart(),
                ]
            }
            Some(Row::Backup(at)) => {
                let backup = self.backups.value().and_then(|all| all.backups.get(*at));
                match backup.filter(|one| one.problem.is_none() && one.missing > 0) {
                    Some(backup) => {
                        vec![does("Bring back", Act::BringBack(backup.reference.clone()))]
                    }
                    None => return,
                }
            }
            _ => return,
        };
        window.focus(&self.focus, cx);
        let chosen = Self::act;
        self.menu.open(
            ("Stash actions", entries),
            at,
            window,
            cx,
            |this| &mut this.menu,
            chosen,
        );
    }

    fn go(&mut self, to: usize, cx: &mut Context<Self>) {
        self.cursor = to.min(self.rows.len().saturating_sub(1));
        self.state.scroll_to_reveal_item(self.cursor);
        cx.notify();
    }

    fn row(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(window, cx);
        let on = self.focus.is_focused(window) && self.cursor == at;
        let busy = self.hands.repo.read(cx).is_busy();
        let base = div()
            .id(row_id("stash-row", at))
            .debug_selector(move || format!("stash-row-{at}"))
            .role(Role::ListItem)
            .w_full()
            .flex()
            .flex_col()
            .gap(px(3.))
            .p(px(6.))
            .rounded(px(8.))
            .border_1()
            .border_color(if on {
                theme.accent.opacity(0.6)
            } else {
                gpui::transparent_black()
            });
        match self.rows.get(at) {
            Some(Row::Entry(_)) => {
                let Some(entry) = self.entry(at, cx) else {
                    return base.into_any_element();
                };
                let shown = self.shown.as_ref().is_some_and(|s| s.key == key(&entry));
                let does = |name: &str, label: &'static str, hint: &'static str, tone, act: Act| {
                    let id = row_id(&format!("stash-{name}"), at);
                    let needs_quiet = matches!(act, Act::Do(..));
                    if busy && needs_quiet {
                        return disabled_button(id, label, "Something is running.", &theme);
                    }
                    button(id, label, tone, &theme)
                        .tab_stop(false)
                        .tooltip(tip(hint))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            cx.stop_propagation();
                            this.cursor = at;
                            this.act(act.clone(), window, cx);
                        }))
                };
                let act = |action: StashAction, tone| {
                    does(
                        action.word(),
                        action.label(),
                        action.consequence(),
                        tone,
                        Act::Do(entry.clone(), action),
                    )
                };
                let preview = if shown { "Close preview" } else { "Preview" };
                base.aria_label(format!("{}, {}", title(&entry), subtitle(&entry)))
                    .child(div().truncate().child(title(&entry).to_string()))
                    .child(caption(subtitle(&entry), &theme))
                    .child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(4.))
                            .child(does(
                                "preview",
                                preview,
                                "Shows what this stash holds",
                                Tone::Neutral,
                                Act::Preview(entry.clone()),
                            ))
                            .child(does(
                                "open",
                                "Open in Diff",
                                "Opens this stash in History's Diff, with every file listed",
                                Tone::Neutral,
                                Act::Open(entry.oid.clone()),
                            ))
                            .child(act(StashAction::Apply, Tone::Primary))
                            .child(act(StashAction::Pop, Tone::Neutral))
                            .child(act(StashAction::Branch, Tone::Neutral))
                            .child(act(StashAction::Drop, Tone::Danger)),
                    )
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                            this.open_menu(at, event.position, window, cx);
                        }),
                    )
                    .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                        this.cursor = at;
                        window.focus(&this.focus, cx);
                        cx.notify();
                    }))
                    .into_any_element()
            }
            Some(Row::BackupsHead) => base
                .child("Backups of the stash list")
                .child(caption(BACKUPS_STAY, &theme))
                .into_any_element(),
            Some(Row::Backup(index)) => {
                let Some(backup) = self.backups.value().and_then(|all| all.backups.get(*index))
                else {
                    return base.into_any_element();
                };
                let after = if let Some(why) = &backup.problem {
                    Some(caption(why.clone(), &theme).into_any_element())
                } else if backup.missing > 0 {
                    let id = row_id("stash-bring-back", at);
                    let label = format!("Bring back {}", backup.missing);
                    let failed = self.hands.repo.read(cx).stash.error().is_some();
                    let reference = backup.reference.clone();
                    let back = if busy || failed {
                        let why = if busy {
                            "Something is running."
                        } else {
                            "The stash list couldn't be read."
                        };
                        disabled_button(id, label, why, &theme)
                    } else {
                        button(id, label, Tone::Neutral, &theme)
                            .tab_stop(false)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.act(Act::BringBack(reference.clone()), window, cx);
                            }))
                    };
                    Some(div().flex().child(back).into_any_element())
                } else {
                    None
                };
                base.child(backup_title(backup))
                    .child(code(removal_line(backup)))
                    .children(after)
                    .into_any_element()
            }
            Some(Row::BackupsCut) => base
                .child(caption(
                    "There are older backups. This line lists all of them:",
                    &theme,
                ))
                .child(code(format!("git for-each-ref {BACKUP_REFS}")))
                .into_any_element(),
            None => base.into_any_element(),
        }
    }

    fn form(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let changed = self.changed(cx).len();
        let flag = |id, label, on: bool, cx: &mut Context<Self>, set: fn(&mut Self)| {
            checkbox(id, label, Some(on), theme)
                .on_click(cx.listener(move |this, _, _, cx| {
                    set(this);
                    cx.notify();
                }))
                .into_any_element()
        };
        let locked = |id, label| {
            let why = "Only staged changes are stashed.";
            disabled_button(id, label, why, theme).into_any_element()
        };
        let (a, b, c) = (
            ("stash-untracked", "Include untracked files"),
            ("stash-keep", "Keep staged changes"),
            ("stash-selected", "Only selected files"),
        );
        let boxes = if self.staged_only {
            vec![locked(a.0, a.1), locked(b.0, b.1), locked(c.0, c.1)]
        } else {
            vec![
                flag(a.0, a.1, self.untracked, cx, |this| {
                    this.untracked = !this.untracked;
                }),
                flag(b.0, b.1, self.keep_index, cx, |this| {
                    this.keep_index = !this.keep_index;
                }),
                flag(c.0, c.1, self.selected_only, cx, |this| {
                    this.selected_only = !this.selected_only;
                }),
            ]
        };
        let staged = flag(
            "stash-staged",
            "Only staged changes",
            self.staged_only,
            cx,
            |this| this.staged_only = !this.staged_only,
        );
        let picker = (self.selected_only && !self.staged_only).then(|| {
            if changed > PICKER_MAX {
                let text = format!("{changed} changed files is too many to pick from here. Stash the whole working tree instead.");
                return caption(text, theme).into_any_element();
            }
            let picked = self
                .changed(cx)
                .iter()
                .filter(|path| self.picked.contains(**path))
                .count();
            div()
                .child(
                    div().h(px(changed.clamp(1, 6) as f32 * 24.)).child(
                        uniform_list(
                            "stash-files",
                            changed,
                            cx.processor(|this, range: Range<usize>, window, cx| {
                                let theme = Theme::of(window, cx);
                                let files: Vec<String> = this.changed(cx)
                                    [range.start..range.end.min(this.changed(cx).len())]
                                    .iter()
                                    .map(|path| path.to_string())
                                    .collect();
                                range
                                    .zip(files)
                                    .map(|(at, path)| {
                                        let on = this.picked.contains(&path);
                                        let id = row_id("stash-file", at);
                                        checkbox(id, path.clone(), Some(on), &theme)
                                            .h(px(24.))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                if !this.picked.remove(&path) {
                                                    this.picked.insert(path.clone());
                                                }
                                                cx.notify();
                                            }))
                                    })
                                    .collect::<Vec<_>>()
                            }),
                        )
                        .size_full(),
                    ),
                )
                .child(caption(format!("{picked} of {changed} selected"), theme))
                .into_any_element()
        });
        let about = if self.staged_only {
            "Unstaged and untracked changes stay. Apply or Pop brings the stashed changes back unstaged; new files stay staged. \"Restore staged state\" brings them back staged."
        } else if self.keep_index {
            "Staged changes remain ready to commit. Ignored files stay in the working tree."
        } else {
            "Ignored files stay in the working tree."
        };
        let save = match self.blocked(cx) {
            Some(why) => disabled_button("stash-save", "Save stash", why, theme),
            None => button("stash-save", "Save stash", Tone::Primary, theme)
                .on_click(cx.listener(|this, _, window, cx| this.save(window, cx))),
        };
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(6.))
            .child(labelled("Stash message", self.message.clone(), theme))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(10.))
                    .children(boxes)
                    .child(staged),
            )
            .children(picker)
            .child(caption(about, theme))
            .child(div().flex().child(save))
            .into_any_element()
    }

    fn preview_pane(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let shown = self.shown.as_ref()?;
        let close = icon_button("stash-preview-close", Icon::X, "Close preview", theme).on_click(
            cx.listener(|this, _, _, cx| {
                this.shown = None;
                cx.notify();
            }),
        );
        let body = match (shown.diff.error(), shown.diff.value()) {
            (Some(why), _) => {
                let text = crate::model::text::failure("read", "the stash", why);
                notice("stash-preview-error", text, Tone::Danger, theme).into_any_element()
            }
            (None, None) => {
                loading("stash-preview-loading", "Reading the stash…", theme, cx).into_any_element()
            }
            (None, Some(diff)) => {
                let cut = diff.truncated.then(|| {
                    let why = diff
                        .truncation_reason
                        .as_deref()
                        .unwrap_or("The diff exceeds the display limit.");
                    let text = format!("Preview is incomplete. {why} Open in Diff lists every file, and reads each on its own.");
                    remark(Icon::AlertTriangle, text, Tone::Warn, theme)
                });
                let rows = uniform_list(
                    "stash-preview-lines",
                    shown.lines.len(),
                    cx.processor(|this, range: Range<usize>, window, cx| {
                        let theme = Theme::of(window, cx);
                        let lines = this.shown.as_ref().map_or(&[][..], |shown| &shown.lines);
                        lines
                            .iter()
                            .skip(range.start)
                            .take(range.len())
                            .map(|line| {
                                let ink = match line.as_bytes().first() {
                                    Some(b'+') => theme.ok,
                                    Some(b'-') => theme.danger,
                                    Some(b'@') => theme.info,
                                    _ => theme.text,
                                };
                                div().whitespace_nowrap().text_color(ink).child(
                                    if line.is_empty() {
                                        " ".to_string()
                                    } else {
                                        line.clone()
                                    },
                                )
                            })
                            .collect::<Vec<_>>()
                    }),
                )
                .flex_1()
                .font_family(CODE_FONT)
                .text_size(TEXT_META);
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .children(cut)
                    .child(rows)
                    .into_any_element()
            }
        };
        Some(
            div()
                .id("stash-preview")
                .debug_selector(|| "stash-preview".into())
                .role(Role::Region)
                .aria_label("Stash preview")
                .h(px(220.))
                .flex()
                .flex_none()
                .flex_col()
                .gap(px(4.))
                .p(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_between()
                        .child(div().min_w_0().truncate().child(shown.title.clone()))
                        .child(close),
                )
                .child(body)
                .into_any_element(),
        )
    }
}

impl Render for StashView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let repo = self.hands.repo.read(cx);
        let count = repo.stash_entries().len();
        let cut = repo.stash.value().is_some_and(|list| list.truncated);
        let wrong = repo.stash.error().map(str::to_string);
        let busy = repo.is_busy();
        let clear = (count > 0 && wrong.is_none()).then(|| {
            if cut {
                let why = "The whole list has to be readable before it can be cleared";
                return disabled_button("stash-clear", "Clear all…", why, &theme);
            }
            if busy {
                let why = "Something is running.";
                return disabled_button("stash-clear", "Clear all…", why, &theme);
            }
            button("stash-clear", "Clear all…", Tone::Danger, &theme)
                .tooltip(tip("Save all stashes in a backup, then clear the list"))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.hands.run(window, cx, async move |hands, cx| {
                        hands.clear_stashes(cx).await;
                    });
                }))
        });
        let hands = self.hands.clone();
        let state = if let Some(why) = wrong {
            let retry = button("stash-retry", "Try again", Tone::Neutral, &theme)
                .on_click(move |_, _, cx| hands.repo.update(cx, |repo, cx| repo.refresh(cx)));
            let what = "The stash list couldn't be read, so this may not be complete";
            Some(failure("stash-failed", what, why, retry, &theme).into_any_element())
        } else if repo.stash.value().is_none() {
            Some(loading("stash-loading", "Reading stashes…", &theme, cx).into_any_element())
        } else if count == 0 {
            Some(
                empty("stash-empty", "No stashed changes", "", &theme)
                    .flex_none()
                    .into_any_element(),
            )
        } else {
            None
        };
        let backups = self.backups.error().map(|why| {
            let text = format!("Backups of cleared stashes couldn't be read: {why}");
            notice("stash-backups-failed", text, Tone::Warn, &theme)
        });
        let ring = theme.accent;
        let rows = (!self.rows.is_empty()).then(|| {
            div()
                .id("stash-list")
                .debug_selector(|| "stash-list".into())
                .key_context(LIST)
                .track_focus(&self.focus)
                .tab_stop(true)
                .role(Role::List)
                .aria_label("Stashes")
                .flex_1()
                .min_h(px(120.))
                .rounded(px(8.))
                .border_1()
                .border_color(gpui::transparent_black())
                .focus_visible(move |style| style.border_color(ring))
                .on_action(cx.listener(|this, _: &Up, _, cx| {
                    this.go(this.cursor.saturating_sub(1), cx);
                }))
                .on_action(cx.listener(|this, _: &Down, _, cx| this.go(this.cursor + 1, cx)))
                .on_action(cx.listener(|this, _: &First, _, cx| this.go(0, cx)))
                .on_action(cx.listener(|this, _: &Last, _, cx| this.go(usize::MAX, cx)))
                .on_action(cx.listener(|this, _: &Preview, _, cx| {
                    if let Some(entry) = this.entry(this.cursor, cx) {
                        this.preview(&entry, cx);
                    }
                }))
                .on_action(cx.listener(|this, _: &ShowMenu, window, cx| {
                    let bounds = this.state.bounds_for_item(this.cursor);
                    let at = bounds.map_or_else(Default::default, |bounds| bounds.bottom_left());
                    this.open_menu(this.cursor, at, window, cx);
                }))
                .child(
                    list(
                        self.state.clone(),
                        cx.processor(|this, at, window, cx| this.row(at, window, cx)),
                    )
                    .size_full(),
                )
        });
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(self.form(&theme, cx))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(10.))
                    .child(format!(
                        "{count} {}",
                        if count == 1 { "entry" } else { "entries" }
                    ))
                    .children((count > 0).then(|| {
                        checkbox(
                            "stash-restore-index",
                            "Restore staged state (--index)",
                            Some(self.restore_index),
                            &theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.restore_index = !this.restore_index;
                            cx.notify();
                        }))
                    }))
                    .child(div().flex_1())
                    .children(clear),
            )
            .children(cut.then(|| {
                let text = format!("Showing {count} entries from a limited stash list. Older or incomplete entries are not shown.");
                remark(Icon::AlertTriangle, text, Tone::Warn, &theme)
            }))
            .children(state)
            .children(backups)
            .children(rows)
            .children(self.preview_pane(&theme, cx))
            .children(self.menu.draw())
    }
}
