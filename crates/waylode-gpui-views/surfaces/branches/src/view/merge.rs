// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Choosing a branch to merge into the one that is checked out.

use gpui::{
    actions, div, prelude::*, px, uniform_list, App, Context, Entity, EventEmitter, FocusHandle,
    Focusable, MouseButton, Role, ScrollStrategy, Subscription, UniformListScrollHandle, Window,
};
use waylode_gpui_views::kit::dialog::{float, frame, Cancel};
use waylode_gpui_views::kit::theme::TEXT_META;
use waylode_gpui_views::kit::widgets::{
    button, caption, code, empty, icon_button, list_row, notice, row_id, toggle_chip, Tone,
};
use waylode_gpui_views::kit::{
    bind, icon, Destination, Icon, TextField, TextFieldEvent, Theme, ToastKind,
};

use super::hands::Hands;
use super::parts::{dialog_head, disabled_button, labelled, remark, HookNotice};
use super::repo::ALREADY_RUNNING;
use crate::model::refs::{
    full_ref, merge_blocked, merge_candidates, squash_notice, MergeRequest, MergeState, MERGE_MODES,
};
use crate::model::text::failure;
use crate::wire::{BranchInfo, MergeMode};

actions!(waylode_merge_dialog, [Next, Previous, First, Last]);

const CHOICES: &str = "MergeChoices";

pub(super) fn bind_keys(cx: &mut App) {
    bind(
        cx,
        CHOICES,
        vec![
            ("down", Box::new(Next)),
            ("right", Box::new(Next)),
            ("up", Box::new(Previous)),
            ("left", Box::new(Previous)),
            ("home", Box::new(First)),
            ("end", Box::new(Last)),
        ],
    );
}

/// The dialog closed.
pub struct Closed;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Origin {
    All,
    Local,
    Remote,
}

pub struct MergeDialog {
    hands: Hands,
    request: MergeRequest,
    path: String,
    search: Entity<TextField>,
    origin: Origin,
    focus: FocusHandle,
    choices: FocusHandle,
    scroll: UniformListScrollHandle,
    hook: Option<Entity<HookNotice>>,
    error: Option<String>,
    _watch: Vec<Subscription>,
}

impl EventEmitter<Closed> for MergeDialog {}

impl Focusable for MergeDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl MergeDialog {
    pub fn new(
        hands: Hands,
        request: MergeRequest,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            TextField::new("merge-search", "Search branches to merge", cx)
                .placeholder("Search local and remote branches…")
        });
        window.focus(&search.focus_handle(cx), cx);
        let watch = vec![
            cx.observe(&hands.repo, |_, _, cx| cx.notify()),
            cx.subscribe(&search, |_, _, event: &TextFieldEvent, cx| {
                if matches!(event, TextFieldEvent::Changed) {
                    cx.notify();
                }
            }),
        ];
        Self {
            path: hands.repo.read(cx).path().unwrap_or_default().to_string(),
            hands,
            request,
            search,
            origin: Origin::All,
            focus: cx.focus_handle(),
            choices: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            hook: None,
            error: None,
            _watch: watch,
        }
    }

    fn candidates<'a>(&self, query: &str, cx: &'a App) -> Vec<&'a BranchInfo> {
        let branches = self.hands.repo.read(cx).branch_list();
        let origin = self.origin;
        let here = branches.iter().filter(|branch| match origin {
            Origin::All => true,
            Origin::Local => !branch.is_remote,
            Origin::Remote => branch.is_remote,
        });
        merge_candidates(here, self.request.target.as_deref(), query)
    }

    fn matches<'a>(&self, cx: &'a App) -> Vec<&'a BranchInfo> {
        self.candidates(&self.search.read(cx).text(), cx)
    }

    fn source<'a>(&self, cx: &'a App) -> Option<&'a BranchInfo> {
        let all = self.hands.repo.read(cx).branch_list();
        merge_candidates(all, self.request.target.as_deref(), "")
            .into_iter()
            .find(|branch| full_ref(branch) == self.request.source_ref)
    }

    fn blocked(&self, cx: &App) -> Option<&'static str> {
        let repo = self.hands.repo.read(cx);
        let operation = match repo.operation.error() {
            Some(why) => Err(why),
            None => Ok(repo.operation.value().and_then(Option::as_ref)),
        };
        let state = MergeState {
            current: repo.current().map(|branch| branch.name.as_str()),
            is_bare: repo.is_bare(),
            is_loading: repo.branches.value().is_none() || repo.operation.value().is_none(),
            operation,
        };
        merge_blocked(&state, &self.request)
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        // While it merges there is nothing to go back to.
        if self.hook.is_none() {
            cx.emit(Closed);
        }
    }

    fn choose(&mut self, source: String, cx: &mut Context<Self>) {
        if self.hook.is_none() {
            self.request.source_ref = source;
            self.error = None;
            cx.notify();
        }
    }

    fn step(&mut self, to: impl FnOnce(Option<usize>, usize) -> usize, cx: &mut Context<Self>) {
        let refs: Vec<String> = self.matches(cx).into_iter().map(full_ref).collect();
        if refs.is_empty() {
            return;
        }
        let now = refs.iter().position(|one| *one == self.request.source_ref);
        let at = to(now, refs.len());
        self.scroll.scroll_to_item(at, ScrollStrategy::Nearest);
        self.choose(refs[at].clone(), cx);
    }

    fn show_selected(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(source) = self.source(cx) else {
            return;
        };
        let (name, remote) = (source.name.clone(), source.is_remote);
        self.origin = if remote {
            Origin::Remote
        } else {
            Origin::Local
        };
        self.search
            .update(cx, |search, cx| search.set_text(&name, cx));
        window.focus(&self.choices, cx);
        cx.notify();
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.hook.is_some() || self.blocked(cx).is_some() {
            return;
        }
        let Some(source) = self.source(cx) else {
            return;
        };
        let (name, source) = (source.name.clone(), full_ref(source));
        let target = self.request.target.clone().unwrap_or_default();
        let (mode, path) = (self.request.mode, self.path.clone());
        let hands = self.hands.clone();
        self.hook = Some(cx.new(|cx| HookNotice::new(hands, cx)));
        self.error = None;
        cx.notify();
        let view = cx.entity();
        self.hands.run(window, cx, async move |hands, cx| {
            let merge =
                move |b: &dyn crate::backend::Backend, r: &str| b.merge_branch(r, &source, mode);
            let answer = hands.act(&path, "merge", merge, cx).await;
            let squashed = mode == MergeMode::Squash;
            let error = match answer {
                Ok(done) => {
                    let (kind, text) = match squash_notice(&done.output).filter(|_| squashed) {
                        Some(said) => (ToastKind::Warning, said.to_string()),
                        None => {
                            let did = if squashed { "Squashed" } else { "Merged" };
                            (ToastKind::Success, format!("{did} {name} into {target}"))
                        }
                    };
                    hands.say(kind, text, cx);
                    None
                }
                Err(why) if why == ALREADY_RUNNING => Some(why),
                Err(why) => Some(failure("merge", &name, &why)),
            };
            view.update(cx, |this, cx| {
                this.hook = None;
                this.error = error;
                if this.error.is_none() {
                    cx.emit(Closed);
                }
                cx.notify();
            });
        });
    }

    fn row(&self, branch: &BranchInfo, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let source = full_ref(branch);
        let selected = source == self.request.source_ref;
        let place = if branch.is_remote { "Remote" } else { "Local" };
        let shape = if branch.is_remote {
            Icon::Cloud
        } else {
            Icon::GitBranch
        };
        let detail = match branch.last_summary.as_str() {
            "" => place.to_string(),
            summary => format!("{place} · {summary}"),
        };
        list_row(
            row_id("merge-choice", &source),
            format!("Select {} branch {}", place.to_lowercase(), branch.name),
            selected,
            theme,
        )
        .role(Role::RadioButton)
        .h(px(40.))
        .child(icon(shape, px(14.), theme.muted))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(div().truncate().child(branch.name.clone()))
                .child(caption(detail, theme).truncate()),
        )
        .children(selected.then(|| icon(Icon::Check, px(14.), theme.accent)))
        .on_click(cx.listener(move |this, _, window, cx| {
            window.focus(&this.choices, cx);
            this.choose(source.clone(), cx);
        }))
    }
}

impl Render for MergeDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let busy = self.hook.is_some();
        let source = self.source(cx).cloned();
        let missing = source.is_none() && !self.request.source_ref.is_empty();
        let blocked = self.blocked(cx);
        let count = self.matches(cx).len();
        let hidden = source.is_some()
            && !self
                .matches(cx)
                .iter()
                .any(|branch| full_ref(branch) == self.request.source_ref);
        let repo = self.hands.repo.read(cx);
        let all = merge_candidates(repo.branch_list(), self.request.target.as_deref(), "");
        let remote = all.iter().filter(|branch| branch.is_remote).count();
        let all = all.len();
        let dirty = !repo.status_list().is_empty();
        let conflicted = repo.conflicted() > 0
            || repo
                .operation
                .value()
                .and_then(Option::as_ref)
                .is_some_and(|operation| operation.conflicted_total > 0);
        let query = self.search.read(cx).text();

        let close = icon_button("merge-close", Icon::X, "Close merge dialog", &theme)
            .on_click(cx.listener(|this, _, _, cx| this.close(cx)));
        let from = div()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .flex()
                    .justify_between()
                    .h(px(24.))
                    .child(caption("From", &theme))
                    .children((!self.request.source_ref.is_empty() && !busy).then(|| {
                        icon_button("merge-clear", Icon::X, "Clear selected branch", &theme)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.choose(String::new(), cx);
                                window.focus(&this.search.focus_handle(cx), cx);
                            }))
                    })),
            )
            .child(match &source {
                Some(branch) => code(branch.name.clone()),
                None if missing => code("Branch unavailable"),
                None => code("Choose a branch"),
            })
            .children(source.as_ref().map(|branch| {
                caption(
                    if branch.is_remote {
                        "Remote branch"
                    } else {
                        "Local branch"
                    },
                    &theme,
                )
            }));
        let into = div()
            .flex_1()
            .min_w_0()
            .child(div().h(px(24.)).child(caption("Into current", &theme)))
            .child(code(
                self.request
                    .target
                    .clone()
                    .unwrap_or_else(|| "No branch checked out".into()),
            ));
        let origins = [
            ("merge-origin-all", "All", all, Origin::All),
            ("merge-origin-local", "Local", all - remote, Origin::Local),
            ("merge-origin-remote", "Remote", remote, Origin::Remote),
        ]
        .map(|(id, label, count, origin)| {
            toggle_chip(
                id,
                format!("{label} {count}"),
                self.origin == origin,
                &theme,
            )
            .aria_label(format!("{label} branches"))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.origin = origin;
                cx.notify();
            }))
        });
        let ring = theme.accent;
        let choices = if count == 0 {
            let what = match self.origin {
                _ if !query.trim().is_empty() => "No branches match your search.",
                Origin::All => "No other branches are available to merge.",
                Origin::Local => "No local branches are available to merge.",
                Origin::Remote => "No remote branches are available to merge.",
            };
            let narrowed = !query.trim().is_empty() || self.origin != Origin::All;
            div()
                .flex()
                .flex_col()
                .h(px(200.))
                .items_center()
                .child(empty("merge-none", what, "", &theme))
                .children(narrowed.then(|| {
                    button("merge-reset", "Reset filters", Tone::Neutral, &theme).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.origin = Origin::All;
                            this.search.update(cx, |search, cx| search.set_text("", cx));
                            cx.notify();
                        }),
                    )
                }))
                .into_any_element()
        } else {
            div()
                .id("merge-choices")
                .debug_selector(|| "merge-choices".into())
                .key_context(CHOICES)
                .track_focus(&self.choices)
                .tab_stop(true)
                .role(Role::RadioGroup)
                .aria_label("Source branches")
                .h(px(200.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .focus_visible(move |style| style.border_color(ring))
                .on_action(cx.listener(|this, _: &Next, _, cx| {
                    this.step(|now, count| now.map_or(0, |at| (at + 1) % count), cx);
                }))
                .on_action(cx.listener(|this, _: &Previous, _, cx| {
                    this.step(
                        |now, count| now.map_or(0, |at| (at + count - 1) % count),
                        cx,
                    );
                }))
                .on_action(cx.listener(|this, _: &First, _, cx| this.step(|_, _| 0, cx)))
                .on_action(cx.listener(|this, _: &Last, _, cx| this.step(|_, count| count - 1, cx)))
                .child(
                    uniform_list(
                        "merge-rows",
                        count,
                        cx.processor(|this, range: std::ops::Range<usize>, window, cx| {
                            let theme = Theme::of(window, cx);
                            let shown: Vec<BranchInfo> = {
                                let all = this.matches(cx);
                                all.into_iter()
                                    .skip(range.start)
                                    .take(range.len())
                                    .cloned()
                                    .collect()
                            };
                            shown
                                .iter()
                                .map(|branch| this.row(branch, &theme, cx).into_any_element())
                                .collect::<Vec<_>>()
                        }),
                    )
                    .track_scroll(&self.scroll)
                    .size_full(),
                )
                .into_any_element()
        };
        let modes = MERGE_MODES.map(|(mode, label, detail)| {
            let on = self.request.mode == mode;
            let edge = if on { theme.accent } else { theme.border };
            let id = row_id("merge-mode", label.to_lowercase().replace(' ', "-"));
            let name = id.to_string();
            div()
                .id(id)
                .debug_selector(move || name)
                .role(Role::RadioButton)
                .aria_label(format!("{label}. {detail}"))
                .aria_selected(on)
                .focusable()
                .tab_stop(true)
                .w(gpui::relative(0.49))
                .p(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(edge)
                .focus_visible(move |style| style.border_color(ring).bg(theme.hover))
                .cursor_pointer()
                .when(on, |this| this.bg(theme.selection))
                .child(label)
                .child(caption(detail, &theme))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if this.hook.is_none() {
                        this.request.mode = mode;
                        cx.notify();
                    }
                }))
        });
        let go = match (busy, blocked, &source) {
            (true, ..) => disabled_button("merge-submit", "Merging…", "It is running.", &theme),
            (_, Some(why), _) => disabled_button("merge-submit", "Merge branch", why, &theme),
            (_, _, None) => {
                let why = "Choose a branch first.";
                disabled_button("merge-submit", "Merge branch", why, &theme)
            }
            _ => button("merge-submit", "Merge branch", Tone::Primary, &theme)
                .on_click(cx.listener(|this, _, window, cx| this.submit(window, cx))),
        };
        let hands = self.hands.clone();
        let foot = div()
            .flex()
            .flex_none()
            .justify_end()
            .gap(px(8.))
            .children((conflicted && !busy).then(|| {
                button("merge-conflicts", "Resolve conflicts", Tone::Warn, &theme).on_click(
                    cx.listener(move |this, _, _, cx| {
                        let to = Destination::View {
                            view: "work",
                            section: Some("conflicts"),
                        };
                        hands.go(to, cx);
                        this.close(cx);
                    }),
                )
            }))
            .children((!busy).then(|| {
                button("merge-cancel", "Cancel", Tone::Neutral, &theme)
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx)))
            }))
            .child(go);
        let uncommitted = (dirty && blocked.is_none() && self.error.is_none()).then(|| {
            let text =
                "You have uncommitted changes. Git may require you to commit or stash them first.";
            remark(Icon::Info, text, Tone::Muted, &theme)
        });
        let view = cx.entity();
        let content = frame("merge-dialog", "Merge branches", px(560.), &theme)
            .track_focus(&self.focus)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &Cancel, _, cx| this.close(cx)))
            .child(dialog_head("Merge branches", close))
            .child(
                div()
                    .id("merge-body")
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(caption(
                        "Choose a source branch to merge into your checked-out branch.",
                        &theme,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .gap(px(10.))
                            .child(from)
                            .child(icon(Icon::ArrowRight, px(14.), theme.muted))
                            .child(into),
                    )
                    .child(labelled(
                        "Search branches to merge",
                        self.search.clone(),
                        &theme,
                    ))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(px(4.))
                            .items_center()
                            .children(origins)
                            .child(caption(
                                format!(
                                    "{count} {} available",
                                    if count == 1 { "branch" } else { "branches" }
                                ),
                                &theme,
                            )),
                    )
                    .children(hidden.then(|| {
                        notice(
                            "merge-hidden",
                            "Your selected source is outside these results.",
                            Tone::Info,
                            &theme,
                        )
                        .child(
                            button("merge-show", "Show selected", Tone::Neutral, &theme).on_click(
                                cx.listener(|this, _, window, cx| this.show_selected(window, cx)),
                            ),
                        )
                    }))
                    .child(choices)
                    .child(caption(
                        "Use arrow keys to choose a branch. Tab moves to merge options.",
                        &theme,
                    ))
                    .children(missing.then(|| {
                        let text =
                            "The selected branch is no longer available. Choose another branch.";
                        notice("merge-missing", text, Tone::Danger, &theme)
                    }))
                    .children(blocked.map(|why| notice("merge-blocked", why, Tone::Warn, &theme)))
                    .children(
                        self.error
                            .clone()
                            .map(|why| notice("merge-error", why, Tone::Danger, &theme)),
                    )
                    .children(uncommitted)
                    .child(
                        div()
                            .id("merge-strategy")
                            .role(Role::RadioGroup)
                            .aria_label("Merge strategy")
                            .flex_none()
                            .text_size(TEXT_META)
                            .child(div().flex().flex_wrap().gap(px(6.)).children(modes)),
                    )
                    .children(self.hook.clone()),
            )
            .child(foot);
        float(content, window, move |_, cx| {
            view.update(cx, |this, cx| this.close(cx));
        })
    }
}
