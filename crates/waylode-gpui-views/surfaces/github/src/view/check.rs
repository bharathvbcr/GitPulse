// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Why one check failed: what it marked in the files, and its job log.

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, Context, Entity, EventEmitter, Role,
    ScrollStrategy, SharedString, Subscription, UniformListScrollHandle, Window,
};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{button, caption, chip, disclosure, link, notice, Tone};
use waylode_gpui_views::kit::{Load, TextField, Theme, ToastKind};

use super::desk::{field_text, hear, press, retry, Desk, Link, Seat, Word};
use super::parts::{column, line, section_title};
use super::AgentTarget;
use crate::model::diff::annotation_tone;
use crate::model::facts::author_name;
use crate::model::handoff::{failed_check_message, FailedCheck};
use crate::model::lists::head_label;
use crate::model::pr_task::{draft, find, PullRequestRef, Subject};
use crate::model::runs::{log_errors, step_error, LogError};
use crate::model::text::failure;
use crate::wire::{
    CheckRunAnnotation, CheckRunAnnotationsReport, CheckRunLogsReport, DiffJumpTarget,
    PullRequestCheckRun, PullRequestDetail,
};

const EXTERNAL: &str =
    "Job logs are only available for GitHub Actions jobs. Open Details to inspect external CI logs.";
const LINE_HEIGHT: f32 = 17.;

/// The head of a pull request as it is written everywhere: `owner:branch` for a
/// fork.
pub fn head_of(pr: &PullRequestDetail) -> String {
    head_label(
        &pr.head_ref,
        pr.is_cross_repository,
        author_name(&pr.head_owner),
    )
}

/// Makes a task for a pull request, unless it has one for the same thing.
pub fn add_task<V: Seat>(
    this: &mut V,
    pr: PullRequestRef,
    subject: Subject,
    cx: &mut Context<V>,
    done: impl FnOnce(&mut V, Option<String>) + 'static,
) {
    let number = pr.number;
    this.read(
        cx,
        move |link| {
            let id = link.backend.register_repository(&link.repo)?;
            let tasks = link.backend.repository_tasks(&id)?;
            if find(&tasks, pr.number, &subject).is_some() {
                return Ok(false);
            }
            link.backend.put_task(None, &draft(&pr, &subject, &id))?;
            Ok(true)
        },
        move |this, made: Result<bool, String>, cx| {
            let problem = match made {
                Ok(true) => {
                    let said = format!("Added a task for #{number}.");
                    this.say(ToastKind::Success, said, cx);
                    None
                }
                Ok(false) => {
                    let said = format!("#{number} already has a task for this.");
                    this.say(ToastKind::Info, said, cx);
                    None
                }
                Err(why) => Some(failure("create", "the task", &why)),
            };
            done(this, problem);
        },
    );
}

pub fn pr_ref(pr: &PullRequestDetail, head_oid: &str) -> PullRequestRef {
    PullRequestRef {
        number: pr.number,
        title: pr.title.clone(),
        url: pr.url.clone(),
        head_ref: head_of(pr),
        head_oid: head_oid.into(),
    }
}

/// Lines of a log: only those on screen are drawn. `current` is marked.
pub fn log_lines(
    id: impl Into<SharedString>,
    lines: Rc<Vec<SharedString>>,
    current: Option<usize>,
    scroll: Option<&UniformListScrollHandle>,
    theme: &Theme,
) -> AnyElement {
    let count = lines.len();
    let mark = theme.tint(theme.danger);
    let id = id.into();
    let widest = (0..count).max_by_key(|at| lines[*at].len());
    let list = uniform_list(id.clone(), count, move |range: Range<usize>, _, _| {
        range
            .map(|at| {
                div()
                    .h(px(LINE_HEIGHT))
                    .whitespace_nowrap()
                    .when(current == Some(at), |this| this.bg(mark))
                    .child(lines[at].clone())
            })
            .collect()
    })
    .with_width_from_item(widest)
    .with_horizontal_sizing_behavior(gpui::ListHorizontalSizingBehavior::Unconstrained)
    .size_full();
    let list = match scroll {
        Some(scroll) => list.track_scroll(scroll),
        None => list,
    };
    div()
        .id(id.clone())
        .debug_selector(move || id.to_string())
        .role(Role::Log)
        .aria_label("Job log")
        .h(px((count as f32 * LINE_HEIGHT + 12.).min(260.)))
        .p(px(6.))
        .rounded(px(6.))
        .border_1()
        .border_color(theme.border)
        .bg(theme.bg)
        .font_family(CODE_FONT)
        .text_size(TEXT_META)
        .child(list)
        .into_any_element()
}

fn holding(lines: &[String], query: &str) -> (Rc<Vec<SharedString>>, Vec<usize>) {
    let hits = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| query.is_empty() || line.to_lowercase().contains(query));
    let (at, text): (Vec<_>, Vec<_>) = hits
        .map(|(at, line)| (at, SharedString::from(line.clone())))
        .unzip();
    (Rc::new(text), at)
}

pub struct CheckView {
    desk: Desk<Self>,
    key: usize,
    check: PullRequestCheckRun,
    pr: PullRequestDetail,
    annotations: Load<CheckRunAnnotationsReport>,
    logs: Load<CheckRunLogsReport>,
    search: Entity<TextField>,
    /// The steps that were folded or unfolded by hand.
    steps: HashMap<usize, bool>,
    error: Option<usize>,
    scrolls: HashMap<usize, UniformListScrollHandle>,
    adding: bool,
    problem: Option<String>,
    _search: Subscription,
}

impl EventEmitter<Word> for CheckView {}

impl Seat for CheckView {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl CheckView {
    /// `key` tells this check's controls from those of the others.
    pub fn new(
        link: Link,
        key: usize,
        check: PullRequestCheckRun,
        pr: PullRequestDetail,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| {
            let label = format!("Search job logs for {}", check.name);
            TextField::new(format!("log-search-{key}"), label, cx).placeholder("Search job logs…")
        });
        let heard = hear(
            &search,
            window,
            cx,
            |this: &mut Self, _, _| this.error = None,
            |this, _, cx| this.step(true, cx),
        );
        let mut view = Self {
            desk: Desk::new(link),
            key,
            check,
            pr,
            annotations: Load::Idle,
            logs: Load::Idle,
            search,
            steps: HashMap::new(),
            error: None,
            scrolls: HashMap::new(),
            adding: false,
            problem: None,
            _search: heard,
        };
        view.read_annotations(cx);
        view.read_logs(cx);
        view
    }

    pub fn annotations(&self) -> &[CheckRunAnnotation] {
        match self.annotations.value() {
            Some(report) => &report.annotations,
            None => &[],
        }
    }

    fn read_annotations(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.check.check_run_id.filter(|id| *id != 0) else {
            return;
        };
        if self.annotations.is_loading() {
            return;
        }
        self.annotations.start();
        let name = self.check.name.clone();
        self.read(
            cx,
            move |link| {
                let report = link.backend.check_annotations(&link.repo, id);
                let report = report.map_err(|why| failure("load annotations for", &name, &why))?;
                if report.available {
                    return Ok(report);
                }
                Err(report
                    .error
                    .unwrap_or_else(|| "Annotations unavailable.".into()))
            },
            |this, answer, _| this.annotations.finish(answer),
        );
    }

    fn read_logs(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.check.check_run_id.filter(|id| *id != 0) else {
            return;
        };
        if self.logs.is_loading() || !self.check.is_actions_job {
            return;
        }
        self.logs.start();
        let (name, head) = (self.check.name.clone(), self.pr.head_oid.clone());
        self.read(
            cx,
            move |link| {
                let report = link.backend.check_logs(&link.repo, id, &head, true);
                let report = report.map_err(|why| failure("load job logs for", &name, &why))?;
                if report.available {
                    return Ok(report);
                }
                Err(report
                    .error
                    .unwrap_or_else(|| "Job logs unavailable.".into()))
            },
            |this, answer, _| {
                this.error = None;
                this.logs.finish(answer);
            },
        );
    }

    fn errors(&self, cx: &Context<Self>) -> Vec<LogError> {
        let query = field_text(&self.search, cx);
        let report = self.logs.value();
        report.map_or_else(Vec::new, |report| log_errors(report, &query))
    }

    /// Goes to the next error of the log, or the one before.
    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let errors = self.errors(cx);
        self.error = step_error(self.error, forward, errors.len());
        if let Some(hit) = self.error.and_then(|at| errors.get(at)) {
            if let Some(step) = hit.step {
                self.steps.insert(step, true);
            }
            let query = field_text(&self.search, cx).trim().to_lowercase();
            let report = self.logs.value();
            let lines: Option<Vec<String>> = report.map(|report| match hit.step {
                Some(step) => report.steps[step].lines.clone(),
                None => report.log_tail.split('\n').map(str::to_string).collect(),
            });
            let at = lines.and_then(|lines| {
                let (_, rows) = holding(&lines, &query);
                rows.iter().position(|row| *row == hit.line)
            });
            let scroll = self.scrolls.entry(hit.step.unwrap_or(usize::MAX));
            if let Some(at) = at {
                scroll
                    .or_default()
                    .scroll_to_item(at, ScrollStrategy::Center);
            }
        }
        cx.notify();
    }

    fn message(&self) -> String {
        failed_check_message(
            &FailedCheck {
                workflow: &self.check.workflow_name,
                name: &self.check.name,
                pr: Some((self.pr.number, &self.pr.title)),
                branch: &head_of(&self.pr),
                head_oid: &self.pr.head_oid,
            },
            self.logs.value(),
        )
    }

    fn add(&mut self, cx: &mut Context<Self>) {
        self.adding = true;
        self.problem = None;
        let subject = Subject::Check {
            check: self.check.clone(),
            logs: self.logs.value().cloned(),
        };
        let pr = pr_ref(&self.pr, &self.pr.head_oid);
        add_task(self, pr, subject, cx, |this, problem| {
            this.adding = false;
            this.problem = problem;
        });
        cx.notify();
    }

    fn marks(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut out: Vec<AnyElement> = Vec::new();
        let say = |text: &'static str| caption(text, theme).into_any_element();
        match &self.annotations {
            Load::Idle => out.push(say("This is a commit status, not a check run, so GitHub keeps no annotations or logs for it.")),
            Load::Loading { last: None } => out.push(say("Loading annotations…")),
            Load::Failed { message, last: None } => {
                let text = message.clone();
                out.push(
                    retry("annotations-failed", text, theme, cx, |this: &mut Self, _, cx| {
                        this.read_annotations(cx)
                    })
                    .into_any_element(),
                );
            }
            _ => {}
        }
        let Some(report) = self.annotations.value() else {
            return out;
        };
        if report.annotations.is_empty() {
            out.push(say("No check-run annotations reported by GitHub."));
        }
        for (at, mark) in report.annotations.iter().enumerate() {
            let level = match mark.annotation_level.as_str() {
                "" => "notice",
                level => level,
            };
            let place = (!mark.path.is_empty()).then(|| {
                let named = match mark.start_line {
                    0 => mark.path.clone(),
                    line => format!("{}:{line}", mark.path),
                };
                let target = DiffJumpTarget {
                    path: mark.path.clone(),
                    line: mark.start_line.max(1),
                };
                link(format!("annotation-{}-{at}", self.key), named, theme)
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(Word::Jump(target.clone()))))
            });
            out.push(
                column()
                    .gap(px(2.))
                    .child(
                        line()
                            .child(chip(level.to_string(), annotation_tone(level), theme))
                            .children(place)
                            .child(mark.title.clone()),
                    )
                    .when(!mark.message.is_empty(), |this| {
                        this.child(caption(mark.message.clone(), theme))
                    })
                    .into_any_element(),
            );
        }
        if report.truncated {
            let text = format!(
                "Showing first {} annotations; open Details on GitHub for more.",
                report.annotations.len()
            );
            out.push(caption(text, theme).into_any_element());
        }
        out
    }

    fn log(&mut self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let key = self.key;
        let reading = self.logs.is_loading();
        let actions = self.check.is_actions_job;
        let report = self.logs.value().cloned();
        let cached = report.as_ref().is_some_and(|report| report.cached);
        let mut body = column().child(
            line()
                .child(section_title("Job logs").flex_1())
                .when(cached, |this| {
                    this.child(chip("cached", Tone::Muted, theme))
                })
                .when(actions && !reading, |this| {
                    this.child(
                        button(
                            format!("logs-refresh-{key}"),
                            "Refresh logs",
                            Tone::Neutral,
                            theme,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.read_logs(cx))),
                    )
                }),
        );
        if !actions {
            return body.child(caption(EXTERNAL, theme));
        }
        if reading {
            body = body.child(caption("Loading Actions job logs…", theme));
        }
        if let Some(why) = self.logs.error() {
            let text = why.to_string();
            body = body.child(retry(
                "logs-failed",
                text,
                theme,
                cx,
                |this: &mut Self, _, cx| this.read_logs(cx),
            ));
        }
        let Some(report) = report else { return body };
        let errors = self.errors(cx);
        let none = errors.is_empty().then_some("No error line was found");
        let query = field_text(&self.search, cx).trim().to_lowercase();
        let current = self.error.and_then(|at| errors.get(at)).cloned();
        body = body.child(
            line()
                .child(div().flex_1().min_w(px(140.)).child(self.search.clone()))
                .child(press(
                    format!("log-previous-{key}"),
                    "Prev error",
                    Tone::Neutral,
                    none,
                    theme,
                    cx,
                    |this: &mut Self, _, cx| this.step(false, cx),
                ))
                .child(press(
                    format!("log-next-{key}"),
                    "Next error",
                    Tone::Neutral,
                    none,
                    theme,
                    cx,
                    |this: &mut Self, _, cx| this.step(true, cx),
                ))
                .when(!errors.is_empty(), |this| {
                    let at = self.error.map_or(0, |at| at + 1);
                    this.child(caption(format!("{at}/{}", errors.len()), theme))
                }),
        );
        if let Some(hit) = &current {
            body = body.child(
                notice(
                    format!("log-error-{key}"),
                    hit.text.clone(),
                    Tone::Danger,
                    theme,
                )
                .font_family(CODE_FONT),
            );
        }
        for (at, step) in report.steps.iter().enumerate() {
            let (lines, rows) = holding(&step.lines, &query);
            let named = step.name.to_lowercase().contains(&query);
            if !query.is_empty() && rows.is_empty() && !named {
                continue;
            }
            let open = self.steps.get(&at).copied().unwrap_or(step.has_error);
            body = body.child(
                line()
                    .child(
                        disclosure(
                            format!("log-step-{key}-{at}"),
                            step.name.clone(),
                            open,
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.steps.insert(at, !open);
                            cx.notify();
                        })),
                    )
                    .when(step.has_error, |this| {
                        this.child(chip("error", Tone::Danger, theme))
                    })
                    .child(caption(format!("{} lines", rows.len()), theme)),
            );
            if open {
                let mark = current
                    .as_ref()
                    .filter(|hit| hit.step == Some(at))
                    .and_then(|hit| rows.iter().position(|row| *row == hit.line));
                let scroll = self.scrolls.entry(at).or_default().clone();
                let id = format!("log-lines-{key}-{at}");
                body = body
                    .child(log_lines(id, lines, mark, Some(&scroll), theme))
                    .when(step.truncated, |this| {
                        this.child(caption(
                            "Only this step's last lines and its errors are shown.",
                            theme,
                        ))
                    });
            }
        }
        if let Some(more) = report.steps_omitted.filter(|more| *more > 0) {
            let are = if more == 1 { "step is" } else { "steps are" };
            body = body.child(caption(format!("{more} more {are} not listed."), theme));
        }
        for step in &report.failed_steps {
            body = body.child(
                column()
                    .gap(px(1.))
                    .child(format!("Step failed: {}", step.name))
                    .children(step.error_lines.iter().map(|line| {
                        div()
                            .font_family(CODE_FONT)
                            .text_size(TEXT_META)
                            .text_color(theme.danger)
                            .child(line.clone())
                    })),
            );
        }
        if report.log_tail.is_empty() {
            body = body.child(caption("Job log output was empty.", theme));
        } else {
            let all: Vec<String> = report.log_tail.split('\n').map(str::to_string).collect();
            let (lines, rows) = holding(&all, &query);
            body = if rows.is_empty() {
                body.child(caption("No log lines matched the filter.", theme))
            } else {
                let mark = current
                    .as_ref()
                    .filter(|hit| hit.step.is_none())
                    .and_then(|hit| rows.iter().position(|row| *row == hit.line));
                let scroll = self.scrolls.entry(usize::MAX).or_default().clone();
                let id = format!("log-tail-{key}");
                body.child(log_lines(id, lines, mark, Some(&scroll), theme))
            };
        }
        body.when(report.truncated, |this| {
            let size = (report.total_bytes as f64 / 1024.).round();
            this.child(caption(
                format!("Showing trailing 128 KiB of {size} KiB log output."),
                theme,
            ))
        })
    }
}

impl Render for CheckView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let key = self.key;
        let message = self.message();
        let has_run = self.check.check_run_id.is_some_and(|id| id != 0);
        // A task is only worth making with what the log says, once it is known.
        let waiting = self.check.is_actions_job && has_run && self.logs.is_loading();
        let off = if self.adding {
            Some("The task is being added")
        } else {
            waiting.then_some("The log is still being read")
        };
        let empty = message.is_empty().then_some("There is no log to send");
        let bar = line()
            .child(press(
                format!("check-task-{key}"),
                "Add to tasks",
                Tone::Neutral,
                off,
                &theme,
                cx,
                |this: &mut Self, _, cx| this.add(cx),
            ))
            .child(press(
                format!("check-agent-{key}"),
                "Send to agent",
                Tone::Neutral,
                empty,
                &theme,
                cx,
                |this: &mut Self, _, cx| this.hand_over(this.message(), AgentTarget::Terminal, cx),
            ))
            .child(press(
                format!("check-manvi-{key}"),
                "Send to Manvi",
                Tone::Neutral,
                empty,
                &theme,
                cx,
                |this: &mut Self, _, cx| this.hand_over(this.message(), AgentTarget::Manvi, cx),
            ));
        let marks = self.marks(&theme, cx);
        let log = has_run.then(|| self.log(&theme, cx));
        column()
            .pl(px(12.))
            .border_l_2()
            .border_color(theme.border)
            .child(bar)
            .children(
                self.problem
                    .clone()
                    .map(|why| notice("check-problem", why, Tone::Danger, &theme)),
            )
            .children(marks)
            .children(log)
    }
}
