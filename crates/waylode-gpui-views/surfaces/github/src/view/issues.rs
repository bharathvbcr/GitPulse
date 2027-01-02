// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Open issues, a form for a new one, and tasks made from them for agents.

use std::rc::Rc;

use gpui::{
    div, prelude::*, px, Context, Div, Entity, EventEmitter, Focusable, Subscription, Window,
};
use waylode_gpui_views::kit::event::{Destination, SurfaceEvent};
use waylode_gpui_views::kit::format::now_seconds;
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::widgets::{button, caption, chip, empty, notice, Tone};
use waylode_gpui_views::kit::{Load, TextField, Theme, ToastKind};

use super::desk::{field_text, hear, press, problem_notice, Desk, Link, Problem, Seat, Word};
use super::parts::{column, line, page_button, panel, section_title, split_names};
use super::GitHubEvent;
use crate::model::actions::{change_page, elsewhere_notice, with_verdict, Change, MANVI_REFUSED};
use crate::model::facts::author_name;
use crate::model::issues::{
    find_task, is_text_unread, task_draft, unimported, CATALOG_UNREAD, TEXTS_PER_READ,
};
use crate::model::lists::{filter_issues, relative_age};
use crate::model::runs::Question;
use crate::model::text::failure;
use crate::wire::{GitHubWriteTarget, IssueInfo, IssueTextInfo, TaskCard};

/// Enough to open the tasks; the host knows the section by this name.
fn tasks_page() -> GitHubEvent {
    GitHubEvent::Surface(SurfaceEvent::Go(Destination::View {
        view: "work",
        section: Some("tasks"),
    }))
}

/// The open issues as the last read of GitHub gave them.
#[derive(Clone, Default, PartialEq)]
pub struct Listed {
    pub issues: Rc<Vec<IssueInfo>>,
    pub truncated: bool,
    pub error: Option<String>,
}

struct Note {
    text: String,
    tone: Tone,
    tasks: bool,
}

/// Makes tasks one after the other. Each failure is kept beside what was made.
fn make_tasks(link: &Link, issues: &[IssueInfo]) -> Result<(Vec<TaskCard>, Vec<String>), String> {
    let id = link.backend.register_repository(&link.repo)?;
    let numbers: Vec<u64> = issues.iter().map(|issue| issue.number).collect();
    let mut texts: Vec<IssueTextInfo> = Vec::new();
    for some in numbers.chunks(TEXTS_PER_READ) {
        // A task without the text still links to its issue, and says so.
        texts.extend(
            link.backend
                .issue_texts(&link.repo, some)
                .unwrap_or_default(),
        );
    }
    let (mut made, mut failed) = (Vec::new(), Vec::new());
    for issue in issues {
        let text = texts.iter().find(|text| text.number == issue.number);
        match link.backend.put_task(None, &task_draft(issue, &id, text)) {
            Ok(task) => made.push(task),
            Err(why) => failed.push(why),
        }
    }
    Ok((made, failed))
}

pub struct IssuesView {
    desk: Desk<Self>,
    listed: Listed,
    filter: Entity<TextField>,
    tasks: Load<Vec<TaskCard>>,
    tasks_turn: Turn,
    note: Option<Note>,
    problem: Option<Problem>,
    form: bool,
    target: Load<GitHubWriteTarget>,
    title: Entity<TextField>,
    body: Entity<TextField>,
    labels: Entity<TextField>,
    reporting: bool,
    /// The issue a task is made from, or 0 for all of them.
    adding: Option<u64>,
    _heard: Vec<Subscription>,
}

impl EventEmitter<Word> for IssuesView {}

impl Seat for IssuesView {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl IssuesView {
    pub fn new(link: Link, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let filter = cx.new(|cx| {
            TextField::new("issue-filter", "Filter issues", cx).placeholder("Filter issues")
        });
        let title = cx
            .new(|cx| TextField::new("issue-title", "Issue title", cx).placeholder("Issue title"));
        let body = cx.new(|cx| {
            TextField::new("issue-body", "Issue description", cx)
                .placeholder("What happened, what you expected, and how to reproduce it")
                .multiline(3, 12)
        });
        let labels = cx.new(|cx| {
            TextField::new("issue-labels", "Issue labels", cx)
                .placeholder("Labels, comma-separated")
                .with_text("bug")
        });
        let heard = [&filter, &title, &body, &labels]
            .map(|field| hear(field, window, cx, |_: &mut Self, _, _| {}, |_, _, _| {}));
        let mut view = Self {
            desk: Desk::new(link),
            listed: Listed::default(),
            filter,
            tasks: Load::Idle,
            tasks_turn: Turn::default(),
            note: None,
            problem: None,
            form: false,
            target: Load::Idle,
            title,
            body,
            labels,
            reporting: false,
            adding: None,
            _heard: heard.into(),
        };
        view.read_tasks(cx);
        view
    }

    pub fn set(&mut self, listed: Listed, cx: &mut Context<Self>) {
        if self.listed != listed {
            self.listed = listed;
            self.read_tasks(cx);
            cx.notify();
        }
    }

    /// Reads which issues have a task. The host calls it when tasks changed.
    pub fn read_tasks(&mut self, cx: &mut Context<Self>) {
        let turn = self.tasks_turn.next();
        self.tasks.start();
        self.read(
            cx,
            |link| {
                let id = link.backend.register_repository(&link.repo)?;
                link.backend.repository_tasks(&id)
            },
            move |this, answer: Result<Vec<TaskCard>, String>, _| {
                if !this.tasks_turn.is_current(turn) {
                    return;
                }
                // An old list would let an issue become a second task.
                this.tasks = match answer {
                    Ok(tasks) => Load::Ready(tasks),
                    Err(why) => Load::Failed {
                        message: failure("read", "the task list", &why),
                        last: None,
                    },
                };
            },
        );
    }

    fn working(&self) -> Option<&'static str> {
        if self.reporting {
            Some("An issue is being reported")
        } else {
            self.adding.map(|_| "Tasks are being made")
        }
    }

    fn say_here(&mut self, text: impl Into<String>, tone: Tone, tasks: bool) {
        self.note = Some(Note {
            text: text.into(),
            tone,
            tasks,
        });
    }

    fn toggle_form(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.form = !self.form;
        cx.notify();
        if !self.form {
            return;
        }
        window.focus(&self.title.focus_handle(cx), cx);
        self.target = Load::Idle;
        self.target.start();
        self.read(
            cx,
            |link| {
                let read = link.backend.write_target(&link.repo);
                read.map_err(|why| failure("read", "the repository the issue would go to", &why))
            },
            |this, answer, _| this.target.finish(answer),
        );
    }

    fn report(&mut self, cx: &mut Context<Self>) {
        let title = field_text(&self.title, cx).trim().to_string();
        let Some(target) = self.target.value().cloned() else {
            return;
        };
        if title.is_empty() || self.working().is_some() {
            return;
        }
        let body = field_text(&self.body, cx);
        let labels = split_names(&field_text(&self.labels, cx));
        self.reporting = true;
        self.note = None;
        self.problem = None;
        self.read(
            cx,
            move |link| {
                let repository = &target.repository;
                link.backend
                    .create_issue(&link.repo, &title, &body, &labels, repository)
                    .map_err(|error| match error.manvi_rule {
                        None => failure("report", "the issue", &error.message).into(),
                        Some(_) => Problem {
                            message: failure("report", "the issue", MANVI_REFUSED),
                            page: change_page(repository, &Change::Issue),
                        },
                    })
            },
            |this, answer, cx| {
                this.reporting = false;
                match answer {
                    Ok(done) => {
                        let said = with_verdict("Issue reported", &done.policy);
                        this.title.update(cx, |field, cx| field.set_text("", cx));
                        this.body.update(cx, |field, cx| field.set_text("", cx));
                        this.form = false;
                        this.open_url(&done.output, cx);
                        cx.emit(Word::Changed(format!("{said}.")));
                    }
                    Err(why) => this.problem = Some(why),
                }
            },
        );
        cx.notify();
    }

    fn add(&mut self, issues: Vec<IssueInfo>, one: bool, cx: &mut Context<Self>) {
        if self.working().is_some() {
            return;
        }
        self.adding = Some(if one { issues[0].number } else { 0 });
        self.note = None;
        let number = issues[0].number;
        self.read(
            cx,
            move |link| make_tasks(link, &issues),
            move |this, answer, cx| {
                this.adding = None;
                let (made, failed) = match answer {
                    Ok(done) => done,
                    Err(why) => {
                        let (verb, what) = if one {
                            ("create", "the task")
                        } else {
                            ("add", "issues to tasks")
                        };
                        this.say_here(failure(verb, what, &why), Tone::Danger, false);
                        return;
                    }
                };
                let count = made.len();
                let missing = made.iter().filter(|task| is_text_unread(task)).count();
                if let Some(tasks) = this.tasks.value_mut() {
                    tasks.splice(0..0, made);
                }
                let s = if count == 1 { "" } else { "s" };
                if let Some(why) = failed.first() {
                    let text = if one {
                        failure("create", "the task", why)
                    } else {
                        format!("Added {count} tasks. Couldn't add {}. {why}", failed.len())
                    };
                    this.say_here(text, Tone::Danger, count > 0);
                } else if one {
                    let unread = if missing > 0 {
                        " Couldn't read the issue's description, so the task only links to it."
                    } else {
                        ""
                    };
                    this.say(
                        ToastKind::Success,
                        format!("Created task for issue #{number}"),
                        cx,
                    );
                    this.say_here(
                        format!("Task [#{number}] created. Available on the Tasks board for agent handoff.{unread}"),
                        Tone::Info,
                        true,
                    );
                } else {
                    let unread = match missing {
                        0 => String::new(),
                        1 => " Couldn't read the description of 1 issue; those tasks only link to it.".into(),
                        more => format!(" Couldn't read the description of {more} issues; those tasks only link to it."),
                    };
                    this.say(
                        ToastKind::Success,
                        format!("Created {count} task{s} from GitHub issues"),
                        cx,
                    );
                    this.say_here(
                        format!("Added {count} task{s} to Tasks board for agent handoff.{unread}"),
                        Tone::Info,
                        true,
                    );
                }
            },
        );
        cx.notify();
    }

    fn add_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(tasks) = self.tasks.value() else {
            self.say_here(CATALOG_UNREAD, Tone::Danger, false);
            return;
        };
        let wanted = unimported(&self.listed.issues, tasks);
        let wanted: Vec<IssueInfo> = wanted.into_iter().cloned().collect();
        let count = wanted.len();
        if count == 0 {
            self.say_here("All open issues are already in tasks.", Tone::Info, false);
            cx.notify();
            return;
        }
        let s = if count == 1 { "" } else { "s" };
        let question = Question {
            title: "Add all issues to tasks?".into(),
            message: format!(
                "Create {count} task{s} from open GitHub issues for coding agents to work on?"
            ),
            confirm: "Add tasks".into(),
            destructive: false,
        };
        self.confirm(question, window, cx, move |this, yes, _, cx| {
            if yes {
                this.add(wanted, false, cx);
            }
        });
    }

    fn bar(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let any = !self.listed.issues.is_empty();
        let unread = self.tasks.value().is_none();
        let off = self
            .working()
            .or(unread.then_some("The existing task list has not been read"));
        let left = self
            .tasks
            .value()
            .map_or(0, |tasks| unimported(&self.listed.issues, tasks).len());
        let all = match (self.adding, left) {
            (Some(0), _) => "Importing…".to_string(),
            (_, 0) => "Add all to tasks".to_string(),
            (_, left) => format!("Add all to tasks ({left})"),
        };
        line()
            .child(
                button("issue-report", "Report issue…", Tone::Neutral, theme)
                    .aria_expanded(self.form)
                    .on_click(cx.listener(|this, _, window, cx| this.toggle_form(window, cx))),
            )
            .when(any && self.tasks.error().is_some(), |this| {
                this.child(
                    button("issue-tasks-retry", "Try again", Tone::Neutral, theme).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.read_tasks(cx);
                            cx.notify();
                        }),
                    ),
                )
            })
            .when(any, |this| {
                this.child(press(
                    "issue-add-all",
                    all,
                    Tone::Neutral,
                    off,
                    theme,
                    cx,
                    |this: &mut Self, window, cx| this.add_all(window, cx),
                ))
            })
    }

    fn report_form(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let untitled = field_text(&self.title, cx).trim().is_empty();
        let target = self.target.value();
        let off = if untitled {
            Some("The issue needs a title")
        } else if target.is_none() {
            Some("Couldn't read which repository the issue would go to")
        } else {
            self.working()
        };
        let label = if self.reporting {
            "Reporting…"
        } else {
            "Report issue"
        };
        let elsewhere = elsewhere_notice(target);
        panel(theme)
            .child(self.title.clone())
            .child(self.body.clone())
            .child(
                line()
                    .child(div().flex_1().min_w(px(160.)).child(self.labels.clone()))
                    .child(press(
                        "issue-send",
                        label,
                        Tone::Primary,
                        off,
                        theme,
                        cx,
                        |this: &mut Self, _, cx| this.report(cx),
                    ))
                    .child(press(
                        "issue-cancel",
                        "Cancel",
                        Tone::Neutral,
                        self.reporting.then_some("An issue is being reported"),
                        theme,
                        cx,
                        |this: &mut Self, window, cx| this.toggle_form(window, cx),
                    )),
            )
            .children(
                self.target
                    .error()
                    .map(|why| notice("issue-target", why.to_string(), Tone::Danger, theme)),
            )
            .children(target.map(|target| {
                if elsewhere.is_empty() {
                    let text = format!("The issue goes to {}.", target.repository);
                    caption(text, theme).into_any_element()
                } else {
                    notice("issue-target", elsewhere, Tone::Warn, theme).into_any_element()
                }
            }))
    }

    fn issue(&self, issue: &IssueInfo, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let number = issue.number;
        let task = self.tasks.value().and_then(|all| find_task(all, number));
        let unread = self.tasks.value().is_none();
        let act = if task.is_some() {
            button(format!("issue-task-{number}"), "In tasks", Tone::Ok, theme)
                .aria_label(format!(
                    "Issue #{number} is in tasks. Open the Tasks board."
                ))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(Word::Out(tasks_page()))))
        } else {
            let label = if self.adding == Some(number) {
                "Adding…"
            } else {
                "Add to tasks"
            };
            let off = self
                .working()
                .or(unread.then_some("The existing task list has not been read"));
            let wanted = issue.clone();
            press(
                format!("issue-add-{number}"),
                label,
                Tone::Neutral,
                off,
                theme,
                cx,
                move |this: &mut Self, _, cx| this.add(vec![wanted.clone()], true, cx),
            )
        };
        let mut facts = vec![match author_name(&issue.author) {
            "" => "unknown author".to_string(),
            name => name.to_string(),
        }];
        let age = relative_age(&issue.updated_at, now_seconds());
        if !age.is_empty() {
            facts.push(format!("updated {age}"));
        }
        if !issue.labels.is_empty() {
            let labels: Vec<&str> = issue.labels.iter().take(4).map(String::as_str).collect();
            facts.push(labels.join(", "));
        }
        panel(theme)
            .flex_row()
            .items_start()
            .child(
                column()
                    .gap(px(2.))
                    .flex_1()
                    .child(format!("#{number} {}", issue.title))
                    .child(caption(facts.join(" · "), theme)),
            )
            .child(act)
            .children(page_button(
                format!("issue-open-{number}"),
                format!("Open issue #{number} on GitHub"),
                &issue.url,
                theme,
                cx,
            ))
    }

    fn list(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let (issues, out) = (&self.listed.issues, column());
        if let Some(why) = self.listed.error.as_ref().filter(|_| issues.is_empty()) {
            let text = format!("Issue listing unavailable: {why}");
            return out.child(notice("issues-failed", text, Tone::Muted, theme));
        }
        if issues.is_empty() {
            let title = if self.listed.truncated {
                "No open issues shown"
            } else {
                "No open issues"
            };
            return out.child(empty("issues-empty", title, "", theme));
        }
        let shown = filter_issues(issues, &field_text(&self.filter, cx));
        if shown.is_empty() {
            let hint = format!("{} open issues are loaded.", issues.len());
            return out
                .child(empty(
                    "issues-none",
                    "No issue matches this filter",
                    hint,
                    theme,
                ))
                .child(line().justify_center().child(
                    button("issues-clear", "Clear filter", Tone::Neutral, theme).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.filter.update(cx, |field, cx| field.set_text("", cx));
                            cx.notify();
                        }),
                    ),
                ));
        }
        out.children(shown.iter().map(|issue| self.issue(issue, theme, cx)))
    }
}

impl Render for IssuesView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let theme = &theme;
        let count = self.listed.issues.len();
        let tasks_failed = self.tasks.error().filter(|_| count > 0).map(|why| {
            let text = format!("Task import paused. Couldn't read the existing task list ({why}), so issues are not checked against it.");
            notice("issue-tasks-failed", text, Tone::Muted, theme)
        });
        let stale = self.listed.error.as_ref().filter(|_| count > 0).map(|why| {
            let text = format!(
                "{} Showing the last list that was read.",
                failure("refresh", "the issues", why)
            );
            notice("issues-stale", text, Tone::Warn, theme)
        });
        let note = self.note.as_ref().map(|note| {
            notice("issue-note", note.text.clone(), note.tone, theme).when(note.tasks, |this| {
                this.child(
                    button("issue-open-tasks", "Open Tasks", Tone::Neutral, theme)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(Word::Out(tasks_page())))),
                )
            })
        });
        let problem = self
            .problem
            .as_ref()
            .map(|why| problem_notice("issue-failed", why, theme, cx));
        column()
            .id("issues")
            .debug_selector(|| "issues".into())
            .gap(px(8.))
            .child(
                line()
                    .child(section_title("Open issues"))
                    .when(count > 0, |this| {
                        this.child(chip(count.to_string(), Tone::Neutral, theme))
                    })
                    .child(div().flex_1())
                    .when(count > 3, |this| {
                        this.child(div().w(px(190.)).child(self.filter.clone()))
                    }),
            )
            .child(self.bar(theme, cx))
            .when(self.form, |this| this.child(self.report_form(theme, cx)))
            .children(tasks_failed)
            .children(stale)
            .children(note)
            .children(problem)
            .child(self.list(theme, cx))
            .when(self.listed.truncated, |this| {
                this.child(div().text_color(theme.warn).child(format!("Showing {count} issues; more open issues exist. This is not complete coverage.")))
            })
            .children(self.desk.draw())
    }
}
