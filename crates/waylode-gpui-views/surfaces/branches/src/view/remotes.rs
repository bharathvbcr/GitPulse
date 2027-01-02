// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The remotes of a repository and how it fetches and pulls from them, with the
//! stashes beside them.

use gpui::{
    div, prelude::*, px, AnyElement, App, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, Subscription, Window,
};
use waylode_gpui_views::kit::format::plural;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::CODE_FONT;
use waylode_gpui_views::kit::widgets::{
    button, caption, card, checkbox, chip, empty, failure, icon_button, loading, notice, row_id,
    segment, segments, surface, tip, toggle_chip, Tone,
};
use waylode_gpui_views::kit::{
    DialogAnswer, DialogSpec, Icon, Load, MenuEntry, SurfaceEvent, TextField, TextFieldEvent,
    Theme, ToastKind,
};

use super::desk::{Desk, HistoryRequest};
use super::hands::Hands;
use super::parts::{cancel_pill, disabled_button, labelled, remark, OpenMenu};
use super::repo::{Repo, Switched};
use super::stash::StashView;
use crate::model::remotes::{
    describe, has_split_urls, host, name_problem, parse_deepen, url_problem, AutoFetch,
    AUTO_FETCH_MINUTES,
};
use crate::wire::{FetchOptions, PullRequest, RemoteChange, RemoteInfo, RemoteList};

#[derive(Clone)]
enum Act {
    FetchFrom(Option<String>),
    PullBy(Option<bool>),
    Every(u32),
}

/// The form that changes a URL of one remote.
struct Editing {
    remote: String,
    push: bool,
    drop_credentials: bool,
    url: Entity<TextField>,
    error: Option<&'static str>,
    _submit: Subscription,
}

pub struct RemotesView {
    hands: Hands,
    focus: FocusHandle,
    stash: Entity<StashView>,
    on_stash: bool,
    list: Load<RemoteList>,
    list_turn: Turn,
    pull_rebase: Option<String>,
    from: Option<String>,
    prune: bool,
    tags: bool,
    prune_tags: bool,
    unshallow: bool,
    deepen: Entity<TextField>,
    /// `None` is what Git is set up to do.
    rebase: Option<bool>,
    menu: OpenMenu<Act>,
    editing: Option<Editing>,
    add_name: Entity<TextField>,
    add_url: Entity<TextField>,
    add_error: Option<&'static str>,
    was_busy: bool,
    _watch: Vec<Subscription>,
}

impl EventEmitter<SurfaceEvent> for RemotesView {}
impl EventEmitter<HistoryRequest> for RemotesView {}

impl Focusable for RemotesView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

const EXAMPLE: &str = "https://github.com/owner/repo.git";

impl RemotesView {
    pub fn new(repo: Entity<Repo>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let desk = cx.new(|cx| Desk::new(repo.clone(), cx));
        let hands = Hands {
            repo: repo.clone(),
            desk: desk.clone(),
        };
        let stash = cx.new(|cx| StashView::new(hands.clone(), window, cx));
        let deepen =
            cx.new(|cx| TextField::new("fetch-deepen", "Deepen commit count", cx).placeholder("—"));
        let add_name =
            cx.new(|cx| TextField::new("remote-name", "Remote name", cx).placeholder("origin"));
        let add_url =
            cx.new(|cx| TextField::new("remote-url", "Remote URL", cx).placeholder(EXAMPLE));
        let add = |this: &mut Self,
                   _: &Entity<TextField>,
                   event: &TextFieldEvent,
                   window: &mut Window,
                   cx: &mut Context<Self>| {
            if matches!(event, TextFieldEvent::Submitted) {
                this.add(window, cx);
            }
        };
        let watch = vec![
            cx.observe(&desk, |_, _, cx| cx.notify()),
            cx.subscribe(&desk, |_, _, event: &SurfaceEvent, cx| {
                cx.emit(event.clone())
            }),
            cx.subscribe(&desk, |_, _, event: &HistoryRequest, cx| {
                cx.emit(event.clone());
            }),
            cx.observe(&repo, |this, repo, cx| {
                let busy = repo.read(cx).is_busy();
                // Something just finished and may have changed the remotes.
                if this.was_busy && !busy {
                    this.load(cx);
                }
                this.was_busy = busy;
                cx.notify();
            }),
            cx.subscribe(&repo, |this, _, _: &Switched, cx| {
                this.list = Load::default();
                this.pull_rebase = None;
                this.from = None;
                this.prune = true;
                this.tags = false;
                this.prune_tags = false;
                this.unshallow = false;
                this.rebase = None;
                this.menu.close();
                this.editing = None;
                this.add_error = None;
                for field in [&this.deepen, &this.add_name, &this.add_url] {
                    field.update(cx, |field, cx| field.set_text("", cx));
                }
                this.load(cx);
            }),
            cx.subscribe(&deepen, |_, _, event: &TextFieldEvent, cx| {
                if matches!(event, TextFieldEvent::Changed) {
                    cx.notify();
                }
            }),
            cx.subscribe_in(&add_name, window, add),
            cx.subscribe_in(&add_url, window, add),
        ];
        let mut this = Self {
            hands,
            focus: cx.focus_handle(),
            stash,
            on_stash: false,
            list: Load::default(),
            list_turn: Turn::default(),
            pull_rebase: None,
            from: None,
            prune: true,
            tags: false,
            prune_tags: false,
            unshallow: false,
            deepen,
            rebase: None,
            menu: OpenMenu::default(),
            editing: None,
            add_name,
            add_url,
            add_error: None,
            was_busy: false,
            _watch: watch,
        };
        this.load(cx);
        this
    }

    /// Shows the stashes instead of the remotes, or the other way round.
    pub fn show_stash(&mut self, on: bool, cx: &mut Context<Self>) {
        self.on_stash = on;
        cx.notify();
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        let turn = self.list_turn.next();
        if self.hands.repo.read(cx).path().is_none() {
            return;
        }
        self.list.start();
        let ask = self.hands.repo.update(cx, |repo, cx| {
            // How a pull is set up only names a choice: without it the words
            // say "git's default".
            repo.ask(
                |b, r| Ok((b.remotes(r), b.pull_rebase_config(r).ok().flatten())),
                cx,
            )
        });
        cx.spawn(async move |this, cx| {
            let Ok((list, rebase)) = ask.await else {
                return;
            };
            // An error here means that the view is gone.
            let _ = this.update(cx, |this, cx| {
                if !this.list_turn.is_current(turn) {
                    return;
                }
                this.list.finish(list);
                this.pull_rebase = rebase;
                let known = |name: &String| this.remotes().iter().any(|one| one.name == *name);
                if this.list.error().is_none() && !this.from.as_ref().is_some_and(known) {
                    this.from = None;
                    this.prune_tags = false;
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn remotes(&self) -> &[RemoteInfo] {
        self.list.value().map_or(&[], |list| &list.remotes)
    }

    fn act(&mut self, act: Act, _: &mut Window, cx: &mut Context<Self>) {
        match act {
            Act::FetchFrom(remote) => {
                if remote.is_none() {
                    self.prune_tags = false;
                    self.unshallow = false;
                }
                self.from = remote;
            }
            Act::PullBy(rebase) => self.rebase = rebase,
            Act::Every(minutes) => self.set_auto_fetch(true, minutes, cx),
        }
        cx.notify();
    }

    fn set_auto_fetch(&mut self, enabled: bool, minutes: u32, cx: &mut Context<Self>) {
        let saved = self.hands.repo.update(cx, |repo, cx| {
            repo.set_auto_fetch(AutoFetch { enabled, minutes }, cx)
        });
        if let Err(why) = saved {
            let text = crate::model::text::failure("save", "the auto-fetch setting", &why);
            self.hands.say(ToastKind::Error, text, cx);
        }
    }

    fn fetch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Ok(deepen) = parse_deepen(&self.deepen.read(cx).text()) else {
            return;
        };
        let one = self.from.is_some();
        let unshallow = self.unshallow && one;
        let prune_tags = self.prune_tags && one;
        let options = FetchOptions {
            prune: Some(self.prune || prune_tags),
            tags: Some(self.tags),
            prune_tags: Some(prune_tags),
            confirmed_prune_tags: None,
            deepen: deepen.filter(|_| one && !unshallow),
            unshallow: Some(unshallow),
        };
        let from = self.from.clone();
        self.hands.run(window, cx, async move |hands, cx| {
            match from {
                Some(remote) if prune_tags => hands.fetch_prune_tags(remote, options, cx).await,
                from => hands.fetch(from, Some(options), cx).await,
            };
        });
    }

    fn add(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = |field: &Entity<TextField>| field.read(cx).text().trim().to_string();
        let (name, url) = (text(&self.add_name), text(&self.add_url));
        self.add_error = name_problem(&name).or_else(|| url_problem(&url));
        cx.notify();
        if self.add_error.is_some() {
            return;
        }
        let fields = [self.add_name.clone(), self.add_url.clone()];
        self.hands.run(window, cx, async move |hands, cx| {
            if hands
                .change_remote(RemoteChange::Add { name, url }, cx)
                .await
            {
                for field in fields {
                    field.update(cx, |field, cx| field.set_text("", cx));
                }
            }
        });
    }

    fn edit(
        &mut self,
        remote: &RemoteInfo,
        push: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = if push {
            remote.push_url.as_ref().or(remote.fetch_url.as_ref())
        } else {
            remote.fetch_url.as_ref()
        };
        let label = if push {
            "New push URL"
        } else {
            "New fetch URL"
        };
        let url = cx.new(|cx| {
            TextField::new(
                "remote-edit-url",
                format!("{label} for {}", remote.name),
                cx,
            )
            .placeholder(EXAMPLE)
            .with_text(now.map_or("", String::as_str))
        });
        let submit = cx.subscribe_in(&url, window, |this, _, event, window, cx| {
            if matches!(event, TextFieldEvent::Submitted) {
                this.apply_url(window, cx);
            }
        });
        window.focus(&url.focus_handle(cx), cx);
        self.editing = Some(Editing {
            remote: remote.name.clone(),
            push,
            drop_credentials: false,
            url,
            error: None,
            _submit: submit,
        });
        cx.notify();
    }

    fn apply_url(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(form) = &mut self.editing else {
            return;
        };
        let url = form.url.read(cx).text().trim().to_string();
        form.error = url_problem(&url);
        cx.notify();
        if form.error.is_some() {
            return;
        }
        let change = RemoteChange::SetUrl {
            name: form.remote.clone(),
            url,
            push: form.push,
            drop_credentials: form.drop_credentials,
        };
        let (field, view) = (form.url.clone(), cx.entity());
        self.hands.run(window, cx, async move |hands, cx| {
            if hands.change_remote(change, cx).await {
                view.update(cx, |this, cx| {
                    // Only the form this came from.
                    this.editing = this.editing.take().filter(|form| form.url != field);
                    cx.notify();
                });
            }
        });
    }

    fn change(&self, change: RemoteChange, window: &mut Window, cx: &mut App) {
        self.hands.run(window, cx, async move |hands, cx| {
            hands.change_remote(change, cx).await;
        });
    }

    fn rename(&self, name: String, window: &mut Window, cx: &mut App) {
        let old = name.clone();
        let spec = DialogSpec::text(
            format!("Rename {name}"),
            format!("New name for {name}"),
            name.clone(),
            "Apply name",
        )
        .message("Its remote-tracking branches move with it.")
        .validate(move |text| {
            if text.trim() == old {
                return Some("The new name is the same as the current one.".into());
            }
            name_problem(text.trim()).map(str::to_string)
        });
        self.hands.run(window, cx, async move |hands, cx| {
            if let DialogAnswer::Confirmed(Some(new_name)) = hands.ask(spec, cx).await {
                let new_name = new_name.trim().to_string();
                hands
                    .change_remote(RemoteChange::Rename { name, new_name }, cx)
                    .await;
            }
        });
    }

    fn open_menu(
        &mut self,
        label: &'static str,
        entries: Vec<MenuEntry<Act>>,
        event: &ClickEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (at, chosen) = (event.position(), Self::act);
        self.menu.open(
            (label, entries),
            at,
            window,
            cx,
            |this| &mut this.menu,
            chosen,
        );
    }

    fn fetch_card(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.hands.repo.read(cx).is_busy();
        let one = self.from.is_some();
        let none = self.remotes().is_empty();
        let depth = parse_deepen(&self.deepen.read(cx).text());
        let label = self.from.clone().unwrap_or_else(|| "All remotes".into());
        let from = if none {
            disabled_button("fetch-from", label, "There is no remote.", theme)
        } else {
            button("fetch-from", label, Tone::Neutral, theme)
                .aria_label("Fetch remote")
                .on_click(cx.listener(|this, event, window, cx| {
                    let mut entries = vec![MenuEntry::new("All remotes", Act::FetchFrom(None))
                        .checked(this.from.is_none())];
                    entries.extend(this.remotes().iter().map(|remote| {
                        let name = &remote.name;
                        MenuEntry::new(name.clone(), Act::FetchFrom(Some(name.clone())))
                            .checked(this.from.as_ref() == Some(name))
                    }));
                    this.open_menu("Fetch remote", entries, event, window, cx);
                }))
        };
        let flag = |id, label, on, hint, cx: &mut Context<Self>, set: fn(&mut Self)| {
            checkbox(id, label, Some(on), theme)
                .tooltip(tip(hint))
                .on_click(cx.listener(move |this, _, _, cx| {
                    set(this);
                    cx.notify();
                }))
                .into_any_element()
        };
        let locked = |id, label, why| disabled_button(id, label, why, theme).into_any_element();
        let prune = if self.prune_tags {
            let why = "Prune tags requires --prune, so prune stays enabled.";
            locked("fetch-prune", "Prune", why)
        } else {
            let hint =
                "Remove remote-tracking references that no longer exist on the remote (--prune).";
            flag("fetch-prune", "Prune", self.prune, hint, cx, |this| {
                this.prune = !this.prune;
            })
        };
        let prune_tags = if one {
            let hint = "Remove local tags absent from the remote (--prune-tags; enables --prune). You see them before anything is deleted.";
            flag(
                "fetch-prune-tags",
                "Prune tags",
                self.prune_tags,
                hint,
                cx,
                |this| {
                    this.prune_tags = !this.prune_tags;
                    this.prune |= this.prune_tags;
                },
            )
        } else {
            let why = "Choose one remote to prune tags. With all remotes, each one would delete the tags only another one has.";
            locked("fetch-prune-tags", "Prune tags", why)
        };
        let unshallow = if one {
            let hint = "Convert a shallow repository into a full clone (--unshallow).";
            flag(
                "fetch-unshallow",
                "Unshallow",
                self.unshallow,
                hint,
                cx,
                |this| {
                    this.unshallow = !this.unshallow;
                },
            )
        } else {
            let why = "Choose one remote to fetch its full history.";
            locked("fetch-unshallow", "Unshallow", why)
        };
        let deepen = if one && !self.unshallow {
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .child("Deepen")
                .child(div().w(px(80.)).child(self.deepen.clone()))
                .into_any_element()
        } else {
            let why = if one {
                "The whole history is fetched."
            } else {
                "Choose one remote to deepen its history."
            };
            locked("fetch-deepen-off", "Deepen", why)
        };
        let fetch = match (busy, none, &depth) {
            (true, ..) => disabled_button("fetch-go", "Fetch", "Something is running.", theme),
            (_, true, _) => disabled_button("fetch-go", "Fetch", "There is no remote.", theme),
            (_, _, Err(why)) => disabled_button("fetch-go", "Fetch", why.clone(), theme),
            _ => button("fetch-go", "Fetch", Tone::Primary, theme)
                .on_click(cx.listener(|this, _, window, cx| this.fetch(window, cx))),
        };
        let tags_hint = "Fetch every tag, also those no fetched branch points at (--tags).";
        let wrap = || div().flex().flex_wrap().items_center().gap(px(10.));

        let strategy = match (self.rebase, &self.pull_rebase) {
            (Some(true), _) => "Rebasing local commits (--rebase)".to_string(),
            (Some(false), _) => "Merging (--no-rebase)".to_string(),
            (None, Some(set)) => format!("pull.rebase ({set})"),
            (None, None) => "git's default (merge)".to_string(),
        };
        let default = match &self.pull_rebase {
            Some(set) => format!("pull.rebase ({set})"),
            None => "git's default (merge)".to_string(),
        };
        let pull = if busy {
            disabled_button("pull-go", "Pull", "Something is running.", theme)
        } else if self.hands.repo.read(cx).current().is_none() {
            disabled_button("pull-go", "Pull", "No branch is checked out.", theme)
        } else {
            button("pull-go", "Pull", Tone::Neutral, theme).on_click(cx.listener(
                |this, _, window, cx| {
                    let request = PullRequest {
                        rebase: this.rebase,
                        ..Default::default()
                    };
                    this.hands.run(window, cx, async move |hands, cx| {
                        hands.pull(request, cx).await;
                    });
                },
            ))
        };
        let repo = self.hands.repo.read(cx);
        let auto = repo.auto_fetch();
        let auto_error = repo.auto_fetch_error().map(|why| {
            let text = crate::model::text::failure_line("The last automatic fetch failed", why);
            notice("auto-fetch-error", text, Tone::Warn, theme)
        });
        let interval = format!("{} min", auto.minutes);
        let interval = if auto.enabled {
            button("auto-fetch-every", interval, Tone::Neutral, theme)
                .aria_label("Auto-fetch interval")
                .on_click(cx.listener(|this, event, window, cx| {
                    let now = this.hands.repo.read(cx).auto_fetch().minutes;
                    let entries = AUTO_FETCH_MINUTES
                        .map(|minutes| {
                            MenuEntry::new(format!("{minutes} min"), Act::Every(minutes))
                                .checked(minutes == now)
                        })
                        .into();
                    this.open_menu("Auto-fetch interval", entries, event, window, cx);
                }))
        } else {
            let why = "Automatic fetching is off.";
            disabled_button("auto-fetch-every", interval, why, theme)
        };
        card(theme)
            .flex_none()
            .child(
                wrap()
                    .child("Fetch")
                    .child(from)
                    .child(prune)
                    .child(flag(
                        "fetch-tags",
                        "Tags",
                        self.tags,
                        tags_hint,
                        cx,
                        |this| this.tags = !this.tags,
                    ))
                    .child(prune_tags)
                    .child(deepen)
                    .child(unshallow)
                    .child(fetch),
            )
            .children(
                depth
                    .err()
                    .map(|why| notice("fetch-deepen-problem", why, Tone::Danger, theme)),
            )
            .child(
                wrap()
                    .child("Pull by")
                    .child(
                        button("pull-by", strategy, Tone::Neutral, theme)
                            .aria_label("Pull by")
                            .on_click(cx.listener(move |this, event, window, cx| {
                                let entry = |label: &str, value| {
                                    MenuEntry::new(label.to_string(), Act::PullBy(value))
                                        .checked(this.rebase == value)
                                };
                                let entries = vec![
                                    entry(&default, None),
                                    entry("Merging (--no-rebase)", Some(false)),
                                    entry("Rebasing local commits (--rebase)", Some(true)),
                                ];
                                this.open_menu("Pull by", entries, event, window, cx);
                            })),
                    )
                    .child(pull)
                    .child(
                        checkbox(
                            "auto-fetch",
                            "Auto-fetch every",
                            Some(auto.enabled),
                            theme,
                        )
                        .tooltip(tip("Off by default. Fetches the open repository in the background. Nothing is fetched while something else runs in it."))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_auto_fetch(!auto.enabled, auto.minutes, cx);
                        })),
                    )
                    .child(interval),
            )
            .children(auto_error)
            .into_any_element()
    }

    fn remote_card(
        &self,
        at: usize,
        remote: &RemoteInfo,
        busy: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = remote.name.clone();
        let press = |prefix: &str, label: &'static str, tone: Tone| {
            let id = row_id(prefix, at);
            if busy {
                disabled_button(id, label, "Something is running.", theme)
            } else {
                button(id, label, tone, theme).aria_label(format!("{label} {name}"))
            }
        };
        let does = |change: RemoteChange| {
            cx.listener(
                move |this: &mut Self, _: &ClickEvent, window: &mut Window, cx| {
                    if !busy {
                        this.change(change.clone(), window, cx);
                    }
                },
            )
        };
        let prune = does(RemoteChange::Prune { name: name.clone() });
        let remove = does(RemoteChange::Remove { name: name.clone() });
        let clear = does(RemoteChange::ClearPushUrl { name: name.clone() });
        let renamed = name.clone();
        let edited = remote.clone();
        let form =
            self.editing
                .as_ref()
                .filter(|form| form.remote == remote.name)
                .map(|form| {
                    let side = |id, label, push: bool, cx: &mut Context<Self>| {
                        let remote = remote.clone();
                        toggle_chip(id, label, form.push == push, theme).on_click(cx.listener(
                            move |this, _, window, cx| this.edit(&remote, push, window, cx),
                        ))
                    };
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(6.))
                        .child(
                            div()
                                .flex()
                                .gap(px(4.))
                                .child(side("remote-edit-fetch", "Fetch URL", false, cx))
                                .child(side("remote-edit-push", "Push URL", true, cx)),
                        )
                        .child(form.url.clone())
                        .children(remote.has_credentials.then(|| {
                            checkbox(
                                "remote-drop-credentials",
                                "Remove the saved password or token (otherwise it is kept)",
                                Some(form.drop_credentials),
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(form) = &mut this.editing {
                                    form.drop_credentials = !form.drop_credentials;
                                    cx.notify();
                                }
                            }))
                        }))
                        .children(
                            form.error
                                .map(|why| notice("remote-edit-error", why, Tone::Danger, theme)),
                        )
                        .child(
                            div()
                                .flex()
                                .gap(px(6.))
                                .child(
                                    button("remote-edit-apply", "Apply URL", Tone::Primary, theme)
                                        .on_click(cx.listener(|this, _, window, cx| {
                                            this.apply_url(window, cx);
                                        })),
                                )
                                .child(
                                    button("remote-edit-cancel", "Cancel", Tone::Neutral, theme)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.editing = None;
                                            cx.notify();
                                        })),
                                ),
                        )
                });
        let place = match (&remote.fetch_url, host(remote.fetch_url.as_deref())) {
            (Some(url), Some(host)) => format!("{url} · {host}"),
            (Some(url), None) => url.clone(),
            (None, _) => "no fetch URL".into(),
        };
        card(theme)
            .flex_none()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .font_weight(FontWeight::MEDIUM)
                            .child(remote.name.clone()),
                    )
                    .children(
                        remote
                            .is_default
                            .then(|| chip("default", Tone::Primary, theme)),
                    )
                    .child(caption(
                        plural(
                            remote.tracking_branches,
                            "tracked branch",
                            "tracked branches",
                        ),
                        theme,
                    )),
            )
            .child(caption(place, theme).font_family(CODE_FONT))
            .children(has_split_urls(remote).then(|| {
                let url = remote.push_url.as_deref().unwrap_or_default();
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(remark(
                        Icon::AlertTriangle,
                        format!("Pushes go elsewhere: {url}"),
                        Tone::Warn,
                        theme,
                    ))
                    .child(
                        press("remote-clear-push", "Clear push URL", Tone::Neutral).on_click(clear),
                    )
            }))
            .children(remote.has_credentials.then(|| {
                let text = "This URL embeds a password or token. It is hidden here and kept when you apply the URL shown, but it is stored in plain text in .git/config.";
                remark(Icon::ShieldAlert, text, Tone::Warn, theme)
            }))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(
                        press("remote-edit", "Set URL", Tone::Neutral).on_click(cx.listener(
                            move |this, _, window, cx| {
                                if !busy {
                                    this.edit(&edited, false, window, cx);
                                }
                            },
                        )),
                    )
                    .child(
                        press("remote-rename", "Rename", Tone::Neutral).on_click(cx.listener(
                            move |this, _, window, cx| {
                                if !busy {
                                    this.rename(renamed.clone(), window, cx);
                                }
                            },
                        )),
                    )
                    .child(press("remote-prune", "Prune", Tone::Neutral).on_click(prune))
                    .child(press("remote-remove", "Remove", Tone::Danger).on_click(remove)),
            )
            .children(form)
            .into_any_element()
    }

    fn page(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let busy = self.hands.repo.read(cx).is_busy();
        let about = match (self.list.error(), self.list.value()) {
            (Some(_), _) => "Couldn't read remotes".to_string(),
            (None, Some(list)) => describe(&list.remotes),
            (None, None) => String::new(),
        };
        let refresh = icon_button("remotes-refresh", Icon::RefreshCw, "Refresh remotes", theme)
            .on_click(cx.listener(|this, _, _, cx| this.load(cx)));
        let body = match (self.list.error(), self.list.value()) {
            (Some(why), _) => failure(
                "remotes-failed",
                "Couldn't read remotes",
                why,
                button("remotes-retry", "Try again", Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.load(cx))),
                theme,
            )
            .into_any_element(),
            (None, None) => {
                loading("remotes-loading", "Reading remotes…", theme, cx).into_any_element()
            }
            (None, Some(list)) if list.remotes.is_empty() => empty(
                "remotes-empty",
                "Nothing to fetch from or push to",
                "Add a remote to sync this repository.",
                theme,
            )
            .into_any_element(),
            (None, Some(list)) => {
                let cut = list.truncated.then(|| {
                    let text = format!(
                        "Showing {} remotes. More exist in .git/config and are not listed.",
                        list.remotes.len()
                    );
                    remark(Icon::AlertTriangle, text, Tone::Warn, theme)
                });
                let cards: Vec<_> = list
                    .remotes
                    .iter()
                    .enumerate()
                    .map(|(at, remote)| self.remote_card(at, remote, busy, theme, cx))
                    .collect();
                div()
                    .flex()
                    .flex_none()
                    .flex_col()
                    .gap(px(8.))
                    .children(cut)
                    .children(cards)
                    .into_any_element()
            }
        };
        let add = if busy {
            disabled_button("remote-add", "Add remote", "Something is running.", theme)
        } else {
            button("remote-add", "Add remote", Tone::Primary, theme)
                .on_click(cx.listener(|this, _, window, cx| this.add(window, cx)))
        };
        div()
            .id("remotes-page")
            .debug_selector(|| "remotes-page".into())
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().child(caption(about, theme)))
                    .child(refresh),
            )
            .child(self.fetch_card(theme, cx))
            .child(body)
            .child(
                card(theme)
                    .flex_none()
                    .child(labelled("Remote name", self.add_name.clone(), theme))
                    .child(labelled("Remote URL", self.add_url.clone(), theme))
                    .child(div().flex().child(add))
                    .children(
                        self.add_error
                            .map(|why| notice("remote-add-error", why, Tone::Danger, theme)),
                    ),
            )
            .into_any_element()
    }
}

impl Render for RemotesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let repo = self.hands.repo.read(cx);
        let open = repo.path().is_some();
        let pill = cancel_pill(&self.hands, &theme, cx);
        let tab = |id, label, on: bool, cx: &mut Context<Self>| {
            segment(id, label, self.on_stash == on, &theme)
                .on_click(cx.listener(move |this, _, _, cx| this.show_stash(on, cx)))
        };
        let body = if !open {
            empty("remotes-closed", "No repository is open.", "", &theme).into_any_element()
        } else if self.on_stash {
            self.stash.clone().into_any_element()
        } else {
            self.page(&theme, cx)
        };
        surface("remotes", "Remotes and stash", &theme)
            .track_focus(&self.focus)
            .gap(px(8.))
            .p(px(10.))
            .child(
                div().flex().flex_none().gap(px(8.)).child(
                    segments("remotes-tabs", "Remotes and stash", &theme)
                        .child(tab("remotes-tab", "Remotes", false, cx))
                        .child(tab("stash-tab", "Stash", true, cx)),
                ),
            )
            .children(pill)
            .child(body)
            .children(self.menu.draw())
            .child(self.hands.desk.clone())
    }
}
