// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What every view of this surface does the same way: reads in the background,
//! questions before a change, menus, and words for the view that holds it.

use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use gpui::{
    div, prelude::*, px, AnyElement, App, Context, Div, Entity, EventEmitter, Pixels, Point,
    SharedString, Stateful, Subscription, Window,
};
use waylode_gpui_views::kit::menu::MenuEvent;
use waylode_gpui_views::kit::widgets::{button, caption, disabled_button, notice, Tone};
use waylode_gpui_views::kit::{
    icon, markdown, Dialog, DialogAnswer, DialogSpec, Icon, Menu, MenuEntry, Prefs, SurfaceEvent,
    TextField, TextFieldEvent, Theme, ToastKind,
};

use super::{AgentTarget, GitHubEvent};
use crate::backend::{GitHubBackend, WriteError};
use crate::model::actions::{
    action_failure, action_number, change_page, describe_action, with_verdict, ActionContext,
    Change, MANVI_REFUSED,
};
use crate::model::runs::{CheckAction, Question};
use crate::model::text::{failure, web_address};
use crate::wire::{DiffJumpTarget, PrAction, PullRequestDetail};

/// One repository, and what answers for it.
#[derive(Clone)]
pub struct Link {
    pub backend: Arc<dyn GitHubBackend>,
    pub prefs: Arc<dyn Prefs>,
    pub repo: String,
}

/// What a view tells the one that holds it.
#[derive(Clone, Debug)]
pub enum Word {
    /// For the host.
    Out(GitHubEvent),
    /// Something changed on GitHub: say so and read again.
    Changed(String),
    /// Another branch is checked out now.
    CheckedOut(String),
    WorktreeOpened(String),
    /// Show this pull request.
    Select(u64),
    /// Show this line in the files of the pull request.
    Jump(DiffJumpTarget),
    /// Work out the merge order of the open pull requests again.
    ReadOrder,
    /// Read everything from GitHub again.
    ReadAgain,
    /// This view is done and can go.
    Close,
}

/// A change that did not happen.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Problem {
    pub message: String,
    /// Where the person can make the change, when Manvi refused it here.
    pub page: Option<String>,
}

impl From<String> for Problem {
    fn from(message: String) -> Self {
        Self {
            message,
            page: None,
        }
    }
}

/// How a change ended.
pub enum Outcome {
    Cancelled,
    /// What to say, with the verdict of Manvi's policy.
    Done(String),
    Failed(Problem),
}

/// Text from GitHub, parsed once.
pub struct Prose {
    source: String,
    pub blocks: Vec<markdown::Block>,
    cut: bool,
    long: bool,
}

type Pick<V> = Rc<dyn Fn(&mut V, &mut Window, &mut Context<V>)>;

pub struct Desk<V: 'static> {
    pub link: Link,
    dialog: Option<(Entity<Dialog>, Subscription)>,
    menu: Option<(Entity<Menu<Pick<V>>>, Subscription)>,
    /// What the person unfolded.
    pub open: HashSet<String>,
    prose: HashMap<String, Rc<Prose>>,
}

impl<V: 'static> Desk<V> {
    pub fn new(link: Link) -> Self {
        Self {
            link,
            dialog: None,
            menu: None,
            open: HashSet::new(),
            prose: HashMap::new(),
        }
    }

    pub fn is_open(&self, key: &str) -> bool {
        self.open.contains(key)
    }

    pub fn toggle(&mut self, key: &str) {
        if !self.open.remove(key) {
            self.open.insert(key.into());
        }
    }

    /// The dialog and the menu that are open, over everything else.
    pub fn draw(&self) -> Vec<AnyElement> {
        let dialog = self.dialog.as_ref().map(|(d, _)| d.clone());
        let menu = self.menu.as_ref().map(|(m, _)| m.clone());
        let dialog = dialog.map(IntoElement::into_any_element);
        dialog
            .into_iter()
            .chain(menu.map(IntoElement::into_any_element))
            .collect()
    }
}

/// One row of a menu and what it does.
pub fn pick<V: 'static>(
    label: impl Into<SharedString>,
    checked: Option<bool>,
    run: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> MenuEntry<Pick<V>> {
    let run: Pick<V> = Rc::new(run);
    let entry = MenuEntry::new(label, run);
    match checked {
        Some(checked) => entry.checked(checked),
        None => entry,
    }
}

pub trait Seat: EventEmitter<Word> + Sized + 'static {
    fn desk(&mut self) -> &mut Desk<Self>;

    fn link(&mut self) -> Link {
        self.desk().link.clone()
    }

    /// Runs `work` away from the window, then gives the answer back. Nothing
    /// happens when this view is gone by then.
    fn read<T: Send + 'static>(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Link) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Context<Self>) + 'static,
    ) {
        let link = self.link();
        let answer = cx.background_spawn(async move { work(&link) });
        cx.spawn(async move |this, cx| {
            let answer = answer.await;
            // An error here means that the view is gone.
            let _ = this.update(cx, |this, cx| {
                done(this, answer, cx);
                cx.notify();
            });
        })
        .detach();
    }

    /// As [`Self::read`], for an answer that opens a dialog or moves the focus.
    fn read_in<T: Send + 'static>(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce(&Link) -> T + Send + 'static,
        done: impl FnOnce(&mut Self, T, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let link = self.link();
        let answer = cx.background_spawn(async move { work(&link) });
        cx.spawn_in(window, async move |this, cx| {
            let answer = answer.await;
            // An error here means that the view is gone.
            let _ = this.update_in(cx, |this, window, cx| {
                done(this, answer, window, cx);
                cx.notify();
            });
        })
        .detach();
    }

    fn ask(
        &mut self,
        spec: DialogSpec,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, DialogAnswer, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let dialog = cx.new(|cx| Dialog::open(spec, window, cx));
        let mut then = Some(then);
        let listen = cx.subscribe_in(&dialog, window, move |this, _, answer, window, cx| {
            this.desk().dialog = None;
            cx.notify();
            if let Some(then) = then.take() {
                then(this, answer.clone(), window, cx);
            }
        });
        self.desk().dialog = Some((dialog, listen));
        cx.notify();
    }

    /// Runs `then` with whether the person agreed.
    fn confirm(
        &mut self,
        question: Question,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, bool, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let spec = DialogSpec::confirm(question.title, question.message, question.confirm);
        let spec = if question.destructive {
            spec.destructive()
        } else {
            spec
        };
        self.ask(spec, window, cx, move |this, answer, window, cx| {
            let yes = matches!(answer, DialogAnswer::Confirmed(_));
            then(this, yes, window, cx);
        });
    }

    /// Asks before typed words are thrown away. Nothing is asked without any.
    #[allow(clippy::too_many_arguments)]
    fn discard(
        &mut self,
        dirty: bool,
        title: &str,
        message: &str,
        confirm: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        if !dirty {
            then(self, window, cx);
            return;
        }
        let question = Question {
            title: title.into(),
            message: message.into(),
            confirm: confirm.into(),
            destructive: true,
        };
        self.confirm(question, window, cx, |this, yes, window, cx| {
            if yes {
                then(this, window, cx);
            }
        });
    }

    fn choose(
        &mut self,
        label: impl Into<SharedString>,
        rows: Vec<MenuEntry<Pick<Self>>>,
        at: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let label = label.into();
        let menu = cx.new(|cx| Menu::open(label, rows, at, window, cx));
        let listen = cx.subscribe_in(&menu, window, |this, menu, event, window, cx| {
            // A menu that was replaced closes after the new one opened.
            let open = &mut this.desk().menu;
            if open.as_ref().is_some_and(|(open, _)| open == menu) {
                *open = None;
            }
            cx.notify();
            if let MenuEvent::Chose(run) = event {
                run(this, window, cx);
            }
        });
        self.desk().menu = Some((menu, listen));
        cx.notify();
    }

    fn say(&mut self, kind: ToastKind, text: impl Into<String>, cx: &mut Context<Self>) {
        cx.emit(Word::Out(GitHubEvent::Surface(SurfaceEvent::toast(
            kind, text,
        ))));
    }

    /// Opens a page of the web. An address of any other kind does nothing.
    fn open_url(&mut self, url: &str, cx: &mut Context<Self>) {
        if let Some(url) = web_address(url) {
            cx.emit(Word::Out(GitHubEvent::Surface(SurfaceEvent::OpenUrl(
                url.into(),
            ))));
        }
    }

    /// Puts text into an agent's prompt. The host places it; the person reads
    /// it there and sends it.
    fn hand_over(&mut self, text: String, to: AgentTarget, cx: &mut Context<Self>) {
        if !text.is_empty() {
            cx.emit(Word::Out(GitHubEvent::HandToAgent { text, to }));
        }
    }

    /// Asks about a change, naming `repository`, and makes it on a yes.
    #[allow(clippy::too_many_arguments)]
    fn act(
        &mut self,
        action: PrAction,
        repository: &str,
        pr: Option<&PullRequestDetail>,
        done: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Outcome, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let context = ActionContext {
            pr,
            ..ActionContext::default()
        };
        let Some(question) = describe_action(&action, repository, &context) else {
            return;
        };
        let (repository, done) = (repository.to_string(), done.to_string());
        self.confirm(question, window, cx, |this, yes, window, cx| {
            if !yes {
                then(this, Outcome::Cancelled, window, cx);
                return;
            }
            this.read_in(
                window,
                cx,
                move |link| {
                    let sent = link.backend.pr_action(&link.repo, &action, &repository);
                    match sent {
                        Ok(sent) => {
                            let said = if sent.output.is_empty() {
                                &done
                            } else {
                                &sent.output
                            };
                            Outcome::Done(with_verdict(said, &sent.policy))
                        }
                        Err(error) => {
                            Outcome::Failed(action_problem(&action, &repository, None, error))
                        }
                    }
                },
                then,
            );
        });
    }

    /// As [`Self::act`], for a job or a run.
    fn act_on_check(
        &mut self,
        action: CheckAction,
        repository: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, Outcome, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let repository = repository.to_string();
        let question = action.question(&repository);
        self.confirm(question, window, cx, |this, yes, window, cx| {
            if !yes {
                then(this, Outcome::Cancelled, window, cx);
                return;
            }
            this.read_in(
                window,
                cx,
                move |link| {
                    let (b, repo) = (&link.backend, &link.repo);
                    let sent = match &action {
                        CheckAction::RerunFailed { run_id, .. } => {
                            b.rerun_run(repo, *run_id, &repository, Some("failed"), None)
                        }
                        CheckAction::RerunJob { run_id, job_id, .. } => {
                            b.rerun_run(repo, *run_id, &repository, Some("job"), Some(*job_id))
                        }
                        CheckAction::CancelRun { run_id, .. } => {
                            b.cancel_run(repo, *run_id, &repository)
                        }
                    };
                    match sent {
                        Ok(sent) => Outcome::Done(with_verdict(&action.done(), &sent.policy)),
                        Err(why) => {
                            let (verb, object) = action.failure();
                            Outcome::Failed(failure(verb, object, &why).into())
                        }
                    }
                },
                then,
            );
        });
    }

    /// Text from GitHub, folded when it is long. `what` names it when it is cut.
    fn prose(
        &mut self,
        key: &str,
        source: &str,
        truncated: bool,
        what: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let text = self.parsed(key, source);
        let unfold = format!("more-{key}");
        let open = self.desk().is_open(&unfold);
        let view = cx.weak_entity();
        let words = markdown::render(
            SharedString::from(format!("prose-{key}")),
            &text.blocks,
            theme,
            move |url, _, cx| {
                // An error here means that the view is gone.
                let _ = view.update(cx, |this, cx| this.open_url(url, cx));
            },
        );
        let words = div()
            .min_w_0()
            .when(text.long && !open, |this| {
                this.max_h(px(288.)).overflow_hidden()
            })
            .child(words);
        let more = text.long.then(|| {
            let label = if open { "Show less" } else { "Show more" };
            button(
                SharedString::from(unfold.clone()),
                label,
                Tone::Neutral,
                theme,
            )
            .aria_expanded(open)
            .on_click(cx.listener(move |this, _, _, cx| {
                this.desk().toggle(&unfold);
                cx.notify();
            }))
        });
        let cut = (truncated || text.cut).then(|| {
            caption(
                format!("The {what} is longer than shown here; open it on GitHub for the rest."),
                theme,
            )
        });
        div()
            .flex()
            .flex_col()
            .items_start()
            .gap(px(6.))
            .min_w_0()
            .child(words.w_full())
            .children(more)
            .children(cut)
    }

    fn parsed(&mut self, key: &str, source: &str) -> Rc<Prose> {
        let prose = &mut self.desk().prose;
        if let Some(text) = prose.get(key).filter(|text| text.source == source) {
            return text.clone();
        }
        let (blocks, cut) = markdown::parse(source);
        let text = Rc::new(Prose {
            source: source.into(),
            blocks,
            cut,
            long: source.lines().count() > 24 || source.len() > 2400,
        });
        prose.insert(key.into(), text.clone());
        text
    }
}

/// `head` is the branch as GitHub names it, for a pull request not opened yet.
pub fn action_problem(
    action: &PrAction,
    repository: &str,
    head: Option<&str>,
    error: WriteError,
) -> Problem {
    let (verb, object) = action_failure(action);
    if error.manvi_rule.is_none() {
        return failure(verb, &object, &error.message).into();
    }
    let change = match action {
        PrAction::Create(create) => Change::Create {
            base: &create.base,
            head: head.or(create.head.as_deref()),
        },
        _ => Change::Number(action_number(action).unwrap_or_default()),
    };
    Problem {
        message: failure(verb, &object, MANVI_REFUSED),
        page: change_page(repository, &change),
    }
}

/// Why a change did not happen, and where else it can be made.
pub fn problem_notice<V: Seat>(
    id: &'static str,
    problem: &Problem,
    theme: &Theme,
    cx: &mut Context<V>,
) -> Stateful<Div> {
    let page = problem.page.clone().map(|page| {
        button(format!("{id}-page"), "Open on GitHub", Tone::Neutral, theme)
            .on_click(cx.listener(move |this, _, _, cx| this.open_url(&page, cx)))
    });
    notice(id, problem.message.clone(), Tone::Danger, theme).children(page)
}

/// A button, or the same button with why it cannot be pressed now.
pub fn press<V: 'static>(
    id: impl Into<SharedString>,
    label: impl Into<SharedString>,
    tone: Tone,
    off: Option<&str>,
    theme: &Theme,
    cx: &mut Context<V>,
    run: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    match off {
        Some(why) => disabled_button(id, label, why.to_string(), theme),
        None => button(id, label, tone, theme)
            .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx))),
    }
}

/// A button that shows a choice and opens its menu.
pub fn select<V: Seat>(
    id: impl Into<SharedString>,
    name: &'static str,
    shown: impl Into<SharedString>,
    off: Option<&str>,
    theme: &Theme,
    cx: &mut Context<V>,
    rows: impl Fn(&mut V) -> Vec<MenuEntry<Pick<V>>> + 'static,
) -> Stateful<Div> {
    let shown = shown.into();
    if let Some(why) = off {
        return disabled_button(id, shown, why.to_string(), theme);
    }
    button(id, shown.clone(), Tone::Neutral, theme)
        .aria_label(format!("{name}: {shown}"))
        .child(icon(Icon::ChevronDown, px(11.), theme.muted))
        .on_click(
            cx.listener(move |this, event: &gpui::ClickEvent, window, cx| {
                let rows = rows(this);
                this.choose(name, rows, event.position(), window, cx);
            }),
        )
}

/// A notice with a button that reads again.
pub fn retry<V: 'static>(
    id: &'static str,
    text: impl Into<SharedString>,
    theme: &Theme,
    cx: &mut Context<V>,
    run: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> Stateful<Div> {
    notice(id, text, Tone::Danger, theme).child(
        button(format!("{id}-retry"), "Try again", Tone::Neutral, theme)
            .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx))),
    )
}

/// Hears a field: what was typed, and `submit` when it is sent from the keys.
pub fn hear<V: 'static>(
    field: &Entity<TextField>,
    window: &mut Window,
    cx: &mut Context<V>,
    changed: impl Fn(&mut V, String, &mut Context<V>) + 'static,
    submit: impl Fn(&mut V, &mut Window, &mut Context<V>) + 'static,
) -> Subscription {
    cx.subscribe_in(
        field,
        window,
        move |this, field, event: &TextFieldEvent, window, cx| match event {
            TextFieldEvent::Changed => {
                let text = field.read(cx).text();
                changed(this, text, cx);
                cx.notify();
            }
            TextFieldEvent::Submitted => submit(this, window, cx),
            TextFieldEvent::Blurred => {}
        },
    )
}

/// Passes the words of a view inside this one on to the host.
pub fn pass_on<V: Seat>(word: &Word, cx: &mut Context<V>) -> bool {
    if matches!(word, Word::Out(_)) {
        cx.emit(word.clone());
        return true;
    }
    false
}

pub fn field_text(field: &Entity<TextField>, cx: &App) -> String {
    field.read(cx).text()
}
