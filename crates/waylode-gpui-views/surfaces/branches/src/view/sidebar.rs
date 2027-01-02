// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The Git side of the sidebar: the checked-out branch and what can be done to
//! it, the branches, the changed files and the commit.

use gpui::{
    actions, div, prelude::*, px, AnyElement, App, ClickEvent, Context, DragMoveEvent, Empty,
    Entity, EventEmitter, FocusHandle, Focusable, FontWeight, MouseButton, Role, ScrollHandle,
    Stateful, Subscription, Window,
};
use waylode_gpui_views::kit::format::plural;
use waylode_gpui_views::kit::theme::{TEXT_META, TEXT_TITLE};
use waylode_gpui_views::kit::widgets::{
    button, caption, divider, empty, icon_button, notice, stacked_bar, surface, tip, Tone,
};
use waylode_gpui_views::kit::{
    bind, icon, Destination, Icon, MenuEntry, SurfaceEvent, Theme, ToastKind,
};

use super::agent_panel::{blocked as agent_blocked, AgentPanel};
use super::branch_list::{BranchList, OpenDialog, RowLayout};
use super::changes::Changes;
use super::cleanup::Cleanup;
use super::composer::{AskAgent, CommitTarget, Composer};
use super::desk::{Desk, HistoryRequest};
use super::hands::Hands;
use super::merge::{Closed, MergeDialog};
use super::parts::{badge, cancel_pill, disabled_button, ink, remark, OpenMenu};
use super::repo::{Repo, Switched};
use super::tag::TagDialog;
use crate::model::commit::{recent_co_authors, Session};
use crate::model::files::summarize;
use crate::model::layout::{
    clamp_width, Layout, DEFAULT_WIDTH, MAX_WIDTH, MIN_WIDTH, RAIL_WIDTH, STEP,
};
use crate::model::refs::{plan_force_push, MergeRequest};
use crate::model::text::failure;
use crate::model::{pins, pull_request};
use crate::wire::{BranchInfo, PullRequest, PushRequest, TrustScope};

actions!(waylode_sidebar_edge, [Narrower, Wider, Narrowest, Widest]);

const EDGE: &str = "SidebarEdge";

pub(super) fn bind_keys(cx: &mut App) {
    bind(
        cx,
        EDGE,
        vec![
            ("left", Box::new(Narrower)),
            ("right", Box::new(Wider)),
            ("home", Box::new(Narrowest)),
            ("end", Box::new(Widest)),
        ],
    );
}

/// How high the branch list is inside the scrolling part.
const BRANCHES_HEIGHT: f32 = 340.;

/// The edge is being dragged.
struct Edge;

#[derive(Clone)]
enum Act {
    Pull(PullRequest),
    PushTo(String, String),
    ForcePush(BranchInfo),
}

enum Overlay {
    Merge(Entity<MergeDialog>),
    Tag(Entity<TagDialog>),
    Cleanup(Entity<Cleanup>),
    Agent(Entity<AgentPanel>),
}

pub struct Sidebar {
    hands: Hands,
    focus: FocusHandle,
    layout: Layout,
    branches: Entity<BranchList>,
    changes: Entity<Changes>,
    composer: Entity<Composer>,
    menu: OpenMenu<Act>,
    body: ScrollHandle,
    overlay: Option<(Overlay, Subscription)>,
    /// Where the keyboard was before the overlay.
    before: Option<FocusHandle>,
    _watch: Vec<Subscription>,
}

impl EventEmitter<SurfaceEvent> for Sidebar {}
impl EventEmitter<HistoryRequest> for Sidebar {}

impl Focusable for Sidebar {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Sidebar {
    pub fn new(repo: Entity<Repo>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let desk = cx.new(|cx| Desk::new(repo.clone(), cx));
        let hands = Hands {
            repo: repo.clone(),
            desk: desk.clone(),
        };
        let branches = cx.new(|cx| BranchList::new(hands.clone(), window, cx));
        let changes = cx.new(|cx| Changes::new(hands.clone(), cx));
        let composer = cx.new(|cx| Composer::new(hands.clone(), window, cx));
        let prefs = repo.read(cx).prefs().clone();
        pins::prune(&*prefs);
        let watch = vec![
            cx.observe(&repo, |_, _, cx| cx.notify()),
            cx.observe(&desk, |_, _, cx| cx.notify()),
            cx.subscribe(&desk, |_, _, event: &SurfaceEvent, cx| {
                cx.emit(event.clone())
            }),
            cx.subscribe(&desk, |_, _, event: &HistoryRequest, cx| {
                cx.emit(event.clone());
            }),
            cx.subscribe(&repo, |this, _, _: &Switched, cx| {
                this.menu.close();
                this.overlay = None;
                this.body.set_offset(Default::default());
                cx.notify();
            }),
            cx.subscribe_in(
                &branches,
                window,
                |this, _, event, window, cx| match event {
                    OpenDialog::Merge(request) => this.open_merge(request.clone(), window, cx),
                    OpenDialog::Tag(at) => this.open_tag(at.clone(), window, cx),
                    OpenDialog::Cleanup => this.open_cleanup(window, cx),
                },
            ),
            cx.subscribe_in(&composer, window, |this, _, _: &AskAgent, window, cx| {
                this.open_agent(window, cx);
            }),
        ];
        Self {
            hands,
            focus: cx.focus_handle(),
            layout: Layout::load(&*prefs),
            branches,
            changes,
            composer,
            menu: OpenMenu::default(),
            body: ScrollHandle::new(),
            overlay: None,
            before: None,
            _watch: watch,
        }
    }

    #[cfg(test)]
    pub(super) fn hands(&self) -> Hands {
        self.hands.clone()
    }

    #[cfg(test)]
    pub(super) fn branch_row(&self, name: &str, cx: &App) -> String {
        self.branches.read(cx).row_of(name)
    }

    /// The agent sessions of this window, which a commit can be credited to.
    pub fn set_sessions(&mut self, sessions: Vec<Session>, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.set_sessions(sessions, cx));
    }

    /// Names and addresses from the newest commits, for the co-author list.
    pub fn set_recent_authors(&mut self, authors: &[(String, String)], cx: &mut Context<Self>) {
        let authors = recent_co_authors(
            authors
                .iter()
                .map(|(name, email)| (name.as_str(), email.as_str())),
        );
        self.composer
            .update(cx, |composer, cx| composer.set_authors(authors, cx));
    }

    /// Makes the next commit a fixup or squash of an older one.
    pub fn set_commit_target(&mut self, target: Option<CommitTarget>, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.set_target(target, cx));
    }

    pub fn set_amending(&mut self, amending: bool, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.set_amending(amending, cx));
    }

    pub fn set_row_layout(&mut self, layout: RowLayout, cx: &mut Context<Self>) {
        self.branches
            .update(cx, |branches, cx| branches.set_layout(layout, cx));
    }

    /// The branch or tag the history view shows, when it changed there.
    pub fn set_shown_ref(&mut self, name: Option<String>, cx: &mut Context<Self>) {
        self.branches
            .update(cx, |branches, cx| branches.set_shown(name, cx));
    }

    /// Asks for a message and commits every change.
    pub fn quick_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.composer
            .update(cx, |composer, cx| composer.quick_commit(window, cx));
    }

    fn show<V: EventEmitter<Closed>>(
        &mut self,
        view: Entity<V>,
        wrap: fn(Entity<V>) -> Overlay,
        before: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.overlay.is_none() {
            self.before = before;
        }
        let listen = cx.subscribe_in(&view, window, |this, _, _: &Closed, window, cx| {
            this.overlay = None;
            let back = this.before.take().unwrap_or_else(|| this.focus.clone());
            window.focus(&back, cx);
            cx.notify();
        });
        self.overlay = Some((wrap(view), listen));
        cx.notify();
    }

    fn open_merge(&mut self, request: MergeRequest, window: &mut Window, cx: &mut Context<Self>) {
        let (hands, before) = (self.hands.clone(), window.focused(cx));
        let view = cx.new(|cx| MergeDialog::new(hands, request, window, cx));
        self.show(view, Overlay::Merge, before, window, cx);
    }

    fn open_tag(
        &mut self,
        at: Option<(String, String)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (hands, before) = (self.hands.clone(), window.focused(cx));
        let view = cx.new(|cx| TagDialog::new(hands, at, window, cx));
        self.show(view, Overlay::Tag, before, window, cx);
    }

    pub fn open_cleanup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.hands.repo.read(cx).path().is_none() {
            return;
        }
        let (hands, before) = (self.hands.clone(), window.focused(cx));
        let view = cx.new(|cx| Cleanup::new(hands, window, cx));
        self.show(view, Overlay::Cleanup, before, window, cx);
    }

    pub fn open_agent(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let (hands, before) = (self.hands.clone(), window.focused(cx));
        let view = cx.new(|cx| AgentPanel::new(hands, window, cx));
        self.show(view, Overlay::Agent, before, window, cx);
    }

    fn save_layout(&mut self, cx: &mut Context<Self>) {
        let saved = self.layout.save(&**self.hands.repo.read(cx).prefs());
        if let Err(why) = saved {
            let text = failure("save", "the sidebar layout", &why);
            self.hands.say(ToastKind::Error, text, cx);
        }
        cx.notify();
    }

    fn collapse(&mut self, collapsed: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.layout.collapsed = collapsed;
        window.focus(&self.focus, cx);
        self.save_layout(cx);
    }

    fn set_width(&mut self, width: f32, cx: &mut Context<Self>) {
        self.layout.width = clamp_width(width);
        self.save_layout(cx);
    }

    fn open_options(&mut self, event: &ClickEvent, window: &mut Window, cx: &mut Context<Self>) {
        let at = event.position();
        let Some(branch) = self.hands.repo.read(cx).current().cloned() else {
            return;
        };
        let path = self.hands.repo.read(cx).path().map(str::to_string);
        let ask = self
            .hands
            .repo
            .update(cx, |repo, cx| repo.ask(|b, r| b.remotes(r), cx));
        cx.spawn_in(window, async move |this, cx| {
            let remotes = ask.await;
            // An error here means that the view is gone.
            let _ = this.update_in(cx, |this, window, cx| {
                if this.hands.repo.read(cx).path() != path.as_deref() {
                    return;
                }
                let entries = push_menu(&branch, remotes);
                let label = "Pull and push options";
                let chosen = Self::act;
                this.menu.open(
                    (label, entries),
                    at,
                    window,
                    cx,
                    |this| &mut this.menu,
                    chosen,
                );
            });
        })
        .detach();
    }

    fn act(&mut self, act: Act, window: &mut Window, cx: &mut Context<Self>) {
        self.hands
            .run(window, cx, async move |hands, cx| match act {
                Act::Pull(request) => {
                    hands.pull(request, cx).await;
                }
                Act::PushTo(remote, branch) => {
                    let headline = format!("Couldn't push to {remote}");
                    let request = PushRequest {
                        remote: Some(remote),
                        branch: Some(branch),
                        ..Default::default()
                    };
                    hands.push(request, &headline, cx).await;
                }
                Act::ForcePush(branch) => hands.force_push(Some(branch), cx).await,
            });
    }

    fn preview_all(&self, cx: &mut App) {
        if let Some(repo) = self.hands.repo.read(cx).path().map(Into::into) {
            let to = Destination::Diff {
                repo,
                commit: None,
                path: None,
                staged: false,
            };
            self.hands.go(to, cx);
        }
    }

    /// Fetch, pull, push and stash. On the rail they are only icons.
    fn remote_buttons(
        &self,
        small: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<Stateful<gpui::Div>> {
        let repo = self.hands.repo.read(cx);
        let busy = |what| repo.is_running_any(what);
        let all = [
            (
                "sidebar-fetch",
                "Fetch",
                "Fetch from remote",
                Icon::DownloadCloud,
                busy("fetch"),
            ),
            (
                "sidebar-pull",
                "Pull",
                "Pull from upstream",
                Icon::ArrowDownToLine,
                busy("pull"),
            ),
            (
                "sidebar-push",
                "Push",
                "Push to upstream",
                Icon::ArrowUpFromLine,
                busy("push"),
            ),
            (
                "sidebar-stash",
                "Stash",
                "Stash changes",
                Icon::Archive,
                busy("stash"),
            ),
        ];
        all.into_iter()
            .filter(|(id, ..)| !small || *id != "sidebar-stash")
            .map(|(id, label, name, shape, busy)| {
                if busy {
                    let label = if small { "…" } else { label };
                    return disabled_button(id, label, "It is running.", theme);
                }
                let it = if small {
                    icon_button(id, shape, name, theme)
                } else {
                    button(id, label, Tone::Neutral, theme)
                        .px(px(8.))
                        .aria_label(name)
                        .tooltip(tip(name))
                };
                it.on_click(cx.listener(move |this, _, window, cx| {
                    this.hands.run(window, cx, async move |hands, cx| match id {
                        "sidebar-fetch" => {
                            hands.fetch(None, None, cx).await;
                        }
                        "sidebar-pull" => {
                            hands.pull(PullRequest::default(), cx).await;
                        }
                        "sidebar-push" => {
                            let request = PushRequest::default();
                            hands.push(request, "Couldn't push", cx).await;
                        }
                        _ => hands.stash(cx).await,
                    });
                }))
            })
            .collect()
    }

    fn agent_button(&self, small: bool, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let hint = "Ask Antigravity or Claude to quickly commit these changes";
        match agent_blocked(self.hands.repo.read(cx)) {
            Some(why) if !small => {
                disabled_button("sidebar-agent", "Ask agent", why, theme).into_any_element()
            }
            Some(_) => div().into_any_element(),
            None => if small {
                icon_button("sidebar-agent", Icon::Sparkles, "Ask agent", theme)
            } else {
                button("sidebar-agent", "Ask agent", Tone::Neutral, theme).tooltip(tip(hint))
            }
            .on_click(cx.listener(|this, _, window, cx| this.open_agent(window, cx)))
            .into_any_element(),
        }
    }

    /// The branch that is checked out, the state of the files and the buttons.
    fn pulse(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let repo = self.hands.repo.read(cx);
        let current = repo.current();
        let pr = current.and_then(|branch| repo.pull_request(branch, &repo.pull_scope()));
        let pr = pr.map(|pr| {
            let (number, hint) = (pr.number, pull_request::line(pr));
            let tone = pull_request::checks(pr).1;
            button("sidebar-pr", format!("#{number}"), tone, theme)
                .aria_label(hint.clone())
                .tooltip(tip(format!("{hint}\n{}", pr.title)))
                .h(px(20.))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(repo) = this.hands.repo.read(cx).path().map(Into::into) {
                        this.hands.go(Destination::PullRequest { repo, number }, cx);
                    }
                }))
        });
        let count =
            |id, text: String, hint: String, color| ink(text, color).id(id).tooltip(tip(hint));
        let ahead = current.map_or(0, |branch| branch.ahead_count);
        let behind = current.map_or(0, |branch| branch.behind_count);
        let (name, hint) = match current {
            Some(branch) => (
                branch.name.clone(),
                format!("Current branch: {}", branch.name),
            ),
            None if repo.branches.value().is_none() => ("…".into(), "Loading branches…".into()),
            None => (
                "detached".into(),
                "No branch is checked out (detached HEAD)".into(),
            ),
        };
        let head = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .child(icon(Icon::GitBranch, px(13.), theme.accent))
            .child(
                div()
                    .id("sidebar-branch")
                    .debug_selector(|| "sidebar-branch".into())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::MEDIUM)
                    .tooltip(tip(hint))
                    .child(name),
            )
            .children(pr)
            .children((ahead > 0).then(|| {
                let hint = format!("{} ahead of upstream", plural(ahead, "commit", "commits"));
                count("sidebar-ahead", format!("↑{ahead}"), hint, theme.ok)
            }))
            .children((behind > 0).then(|| {
                let hint = format!("{} behind upstream", plural(behind, "commit", "commits"));
                count("sidebar-behind", format!("↓{behind}"), hint, theme.warn)
            }))
            .children(current.filter(|branch| branch.is_default).map(|_| {
                badge("default", theme.muted, theme)
                    .id("sidebar-default")
                    .tooltip(tip(
                        "The current branch is this repository's default branch",
                    ))
            }));

        let has_branch = current.is_some();
        let locked = repo.is_running_any("pull") || repo.is_running_any("push");
        let sum = summarize(repo.status_list());
        let loading = repo.statuses.is_loading();
        let failed = repo.statuses.error().is_some();
        let known = repo.statuses.value().is_some();
        let trouble = failed.then(|| {
            let (text, label) = if known {
                ("Status stale", "Refresh")
            } else {
                ("Status unavailable", "Try again")
            };
            let why = repo.git_problem().or(repo.statuses.error());
            let retry = if loading {
                disabled_button("sidebar-retry", label, "It is being read.", theme)
            } else {
                let hands = self.hands.clone();
                button("sidebar-retry", label, Tone::Neutral, theme)
                    .on_click(move |_, _, cx| hands.repo.update(cx, |repo, cx| repo.refresh(cx)))
            };
            let text = format!("{text}: {}", why.unwrap_or_default());
            notice("sidebar-status-failed", text, Tone::Warn, theme).child(retry)
        });
        let state = if !known {
            (!failed).then(|| caption("Loading status…", theme).into_any_element())
        } else if sum.dirty == 0 {
            (!failed).then(|| {
                div()
                    .id("sidebar-clean")
                    .debug_selector(|| "sidebar-clean".into())
                    .tooltip(tip("No uncommitted changes"))
                    .child(remark(
                        Icon::CheckCircle2,
                        "Working tree clean",
                        Tone::Ok,
                        theme,
                    ))
                    .into_any_element()
            })
        } else {
            let rough = if sum.understated > 0 { "~" } else { "" };
            let (plus, minus) = if sum.understated > 0 {
                (theme.warn, theme.warn)
            } else {
                (theme.ok, theme.danger)
            };
            let files = plural(sum.dirty, "changed file", "changed files");
            let conflicts = (sum.conflicted > 0).then(|| {
                let text = plural(sum.conflicted, "conflict", "conflicts");
                badge(text, theme.warn, theme)
            });
            let over = theme.hover;
            let ring = theme.accent;
            Some(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .id("sidebar-dirty")
                            .debug_selector(|| "sidebar-dirty".into())
                            .role(Role::Button)
                            .aria_label(format!("Preview {files}. {}", sum.label()))
                            .focusable()
                            .tab_stop(true)
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .gap(px(6.))
                            .p(px(2.))
                            .rounded(px(6.))
                            .border_1()
                            .border_color(gpui::transparent_black())
                            .focus_visible(move |style| style.border_color(ring))
                            .hover(move |style| style.bg(over))
                            .cursor_pointer()
                            .text_size(TEXT_META)
                            .tooltip(tip(format!(
                                "Preview uncommitted files and modifications\n{}",
                                sum.lines_title()
                            )))
                            .child(ink(format!("{rough}+{}", sum.additions), plus))
                            .child(ink(format!("−{}", sum.deletions), minus))
                            .child(div().min_w_0().truncate().child(files))
                            .children(conflicts)
                            .on_click(cx.listener(|this, _, _, cx| this.preview_all(cx))),
                    )
                    .child(self.agent_button(false, theme, cx))
                    .into_any_element(),
            )
        };
        let bar = known.then(|| {
            let parts = sum
                .segments()
                .into_iter()
                .map(|(_, count, tone)| (count as f32, tone.ink(theme)))
                .collect();
            div()
                .id("sidebar-bar")
                .role(Role::Image)
                .aria_label(sum.label())
                .tooltip(tip(sum.label()))
                .rounded_full()
                .overflow_hidden()
                .bg(theme.border)
                .child(stacked_bar(parts, px(4.)))
        });
        let options = has_branch.then(|| {
            if locked {
                return disabled_button("sidebar-options", "⌄", "It is running.", theme);
            }
            icon_button(
                "sidebar-options",
                Icon::ChevronDown,
                "Pull and push options",
                theme,
            )
            .on_click(cx.listener(|this, event, window, cx| this.open_options(event, window, cx)))
        });
        let mut buttons: Vec<AnyElement> = self
            .remote_buttons(false, theme, cx)
            .into_iter()
            .map(IntoElement::into_any_element)
            .collect();
        if let Some(options) = options {
            buttons.insert(3, options.into_any_element());
        }
        div()
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(6.))
            .px(px(8.))
            .child(head)
            .children(trouble)
            .children(state)
            .children(bar)
            .child(div().flex().flex_wrap().gap(px(4.)).children(buttons))
            .children(cancel_pill(&self.hands, theme, cx))
            .into_any_element()
    }

    /// Offers the approval that is missing: for a repository where only Git
    /// reads work, or whose other worktrees were never covered.
    fn trust(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        let repo = self.hands.repo.read(cx);
        let trust = repo.trust.value()?;
        let (text, label) = match trust.scope {
            TrustScope::Inert => ("Git and Waylode's read tools work in this repository, and nothing in its Git setup runs code. Staging, committing, stashing, scripts, agents and terminals need your approval.", "Trust this repository"),
            TrustScope::Checkout if trust.worktrees > 1 => ("This repository was approved before Waylode covered worktrees, so only its main checkout can be read. The others are left out of comparisons and collision checks.", "Extend trust to every worktree"),
            _ => return None,
        };
        let go = if repo.is_running("trust") {
            disabled_button(
                "trust-go",
                "Waiting for your answer…",
                "It is asked.",
                theme,
            )
        } else {
            button("trust-go", label, Tone::Neutral, theme).on_click(cx.listener(
                |this, _, window, cx| {
                    this.hands.run(window, cx, async move |hands, cx| {
                        hands.extend_trust(cx).await;
                    });
                },
            ))
        };
        Some(
            notice("trust", text, Tone::Info, theme)
                .child(go)
                .into_any_element(),
        )
    }

    fn rail(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let repo = self.hands.repo.read(cx);
        let open = repo.path().is_some();
        let dirty = repo.status_list().len();
        let known = repo.statuses.value().is_some();
        let mut all = vec![icon_button(
            "sidebar-expand",
            Icon::PanelLeftOpen,
            "Expand sidebar",
            theme,
        )
        .on_click(cx.listener(|this, _, window, cx| this.collapse(false, window, cx)))
        .into_any_element()];
        if open {
            let label = if known {
                dirty.to_string()
            } else {
                "?".to_string()
            };
            let tone = if dirty > 0 { Tone::Warn } else { Tone::Neutral };
            let hint = if known {
                plural(dirty, "changed file", "changed files")
            } else {
                "The status is not known.".to_string()
            };
            all.push(
                button("sidebar-dirty", label, tone, theme)
                    .px(px(6.))
                    .aria_label(hint.clone())
                    .tooltip(tip(hint))
                    .on_click(cx.listener(|this, _, _, cx| this.preview_all(cx)))
                    .into_any_element(),
            );
            all.push(self.agent_button(true, theme, cx));
            let buttons = self.remote_buttons(true, theme, cx);
            all.extend(buttons.into_iter().map(IntoElement::into_any_element));
        }
        div()
            .id("sidebar-rail")
            .debug_selector(|| "sidebar-rail".into())
            .flex()
            .flex_col()
            .items_center()
            .gap(px(8.))
            .py(px(8.))
            .children(all)
            .into_any_element()
    }

    fn edge(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let accent = theme.accent;
        div()
            .id("sidebar-edge")
            .debug_selector(|| "sidebar-edge".into())
            .key_context(EDGE)
            .role(Role::Splitter)
            .aria_label("Resize sidebar")
            .aria_orientation(gpui::accesskit::Orientation::Vertical)
            .aria_numeric_value(f64::from(self.layout.width))
            .aria_min_numeric_value(f64::from(MIN_WIDTH))
            .aria_max_numeric_value(f64::from(MAX_WIDTH))
            .focusable()
            .tab_stop(true)
            .absolute()
            .top_0()
            .right_0()
            .h_full()
            .w(px(5.))
            .cursor_col_resize()
            .hover(move |style| style.bg(accent.opacity(0.4)))
            .focus_visible(move |style| style.bg(accent))
            .tooltip(tip("Drag to resize · double-click to reset · ←/→ to nudge"))
            .on_drag(Edge, |_, _, _, cx| cx.new(|_| Empty))
            .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                if event.click_count() == 2 {
                    this.set_width(DEFAULT_WIDTH, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &Narrower, _, cx| {
                this.set_width(this.layout.width - STEP, cx);
            }))
            .on_action(cx.listener(|this, _: &Wider, _, cx| {
                this.set_width(this.layout.width + STEP, cx);
            }))
            .on_action(cx.listener(|this, _: &Narrowest, _, cx| this.set_width(MIN_WIDTH, cx)))
            .on_action(cx.listener(|this, _: &Widest, _, cx| this.set_width(MAX_WIDTH, cx)))
            .into_any_element()
    }
}

fn push_menu(
    branch: &BranchInfo,
    remotes: Result<crate::wire::RemoteList, String>,
) -> Vec<MenuEntry<Act>> {
    let pull = |label: &'static str, hint: &'static str, request| {
        MenuEntry::new(label, Act::Pull(request))
            .icon(Icon::ArrowDownToLine)
            .hint(hint)
    };
    let mut menu = vec![
        pull(
            "Pull (fast-forward only)",
            "stops if it has diverged",
            PullRequest {
                ff_only: Some(true),
                ..Default::default()
            },
        ),
        pull(
            "Pull (rebase)",
            "replays your commits",
            PullRequest {
                rebase: Some(true),
                ..Default::default()
            },
        ),
        pull(
            "Pull (autostash)",
            "sets changes aside",
            PullRequest {
                autostash: Some(true),
                ..Default::default()
            },
        ),
    ];
    let pushes = menu.len();
    match remotes {
        Ok(list) if list.remotes.len() > 1 => {
            menu.extend(list.remotes.into_iter().map(|remote| {
                let act = Act::PushTo(remote.name.clone(), branch.name.clone());
                MenuEntry::new(format!("Push to {}", remote.name), act).icon(Icon::ArrowUpFromLine)
            }));
        }
        Ok(_) => {}
        Err(why) => menu.push(MenuEntry::unavailable("Couldn't list the remotes.", why)),
    }
    menu.push(match plan_force_push(Some(branch)) {
        Ok(_) => MenuEntry::new("Force push…", Act::ForcePush(branch.clone()))
            .icon(Icon::AlertTriangle)
            .danger(),
        Err(why) => MenuEntry::unavailable("Force push…", why),
    });
    let first = menu.remove(pushes).apart();
    menu.insert(pushes, first);
    menu
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let path = self.hands.repo.read(cx).path().map(str::to_string);
        let width = if self.layout.collapsed {
            RAIL_WIDTH
        } else {
            self.layout.width
        };
        let overlay = self.overlay.as_ref().map(|(overlay, _)| match overlay {
            Overlay::Merge(view) => view.clone().into_any_element(),
            Overlay::Tag(view) => view.clone().into_any_element(),
            Overlay::Cleanup(view) => view.clone().into_any_element(),
            Overlay::Agent(view) => view.clone().into_any_element(),
        });
        let root = surface("git-sidebar", "Git sidebar", &theme)
            .track_focus(&self.focus)
            .relative()
            .flex_none()
            .w(px(width))
            .border_r_1()
            .border_color(theme.border)
            .on_drag_move(cx.listener(|this, event: &DragMoveEvent<Edge>, _, cx| {
                let left = event.bounds.left();
                let width = clamp_width(f32::from(event.event.position.x - left));
                if width != this.layout.width {
                    this.layout.width = width;
                    cx.notify();
                }
            }))
            // The width is saved once, where the edge was let go.
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if cx.has_active_drag() {
                        this.save_layout(cx);
                    }
                }),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if cx.has_active_drag() {
                        this.save_layout(cx);
                    }
                }),
            );
        let root = if self.layout.collapsed {
            root.child(self.rail(&theme, cx))
        } else {
            let name = path.as_deref().map_or("No repository", |path| {
                path.trim_end_matches('/')
                    .rsplit('/')
                    .next()
                    .unwrap_or(path)
            });
            let head = div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .px(px(8.))
                .pt(px(6.))
                .child(icon(Icon::FolderGit2, px(15.), theme.accent))
                .child(
                    div()
                        .id("sidebar-repo")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(TEXT_TITLE)
                        .font_weight(FontWeight::SEMIBOLD)
                        .tooltip(tip(path.clone().unwrap_or_else(|| "No repository".into())))
                        .child(name.to_string()),
                )
                .child(
                    icon_button(
                        "sidebar-collapse",
                        Icon::PanelLeftClose,
                        "Collapse sidebar",
                        &theme,
                    )
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.collapse(true, window, cx);
                    })),
                );
            let root = root.gap(px(8.)).child(head);
            let root = if path.is_none() {
                root.child(empty(
                    "sidebar-closed",
                    "No repository is open.",
                    "Open one to see its branches and changes.",
                    &theme,
                ))
            } else {
                root.child(self.pulse(&theme, cx))
                    .child(divider(&theme))
                    .child(
                        div()
                            .id("sidebar-body")
                            .debug_selector(|| "sidebar-body".into())
                            .flex_1()
                            .min_h_0()
                            .overflow_y_scroll()
                            .track_scroll(&self.body)
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .px(px(8.))
                            .children(self.trust(&theme, cx))
                            .child(
                                div()
                                    .flex_none()
                                    .h(px(BRANCHES_HEIGHT))
                                    .child(self.branches.clone()),
                            )
                            .child(self.changes.clone()),
                    )
                    .child(divider(&theme))
                    .child(self.composer.clone())
            };
            root.child(self.edge(&theme, cx))
        };
        root.children(self.menu.draw())
            .children(overlay)
            .child(self.hands.desk.clone())
    }
}
