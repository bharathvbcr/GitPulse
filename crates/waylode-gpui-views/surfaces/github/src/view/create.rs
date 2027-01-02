// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The form that opens a pull request, pushing its branch first when GitHub
//! does not have it.

use std::time::Duration;

use gpui::{
    div, prelude::*, px, Context, Div, Entity, EventEmitter, Focusable, Subscription, Window,
};
use serde_json::{json, Value};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::widgets::{caption, checkbox, chip, notice, Tone};
use waylode_gpui_views::kit::{Load, TextField, Theme};

use super::desk::{
    action_problem, field_text, hear, pick, press, problem_notice, select, Desk, Link, Problem,
    Seat, Word,
};
use super::parts::{line, panel, section_title, split_names};
use super::pull::risk_tone;
use crate::model::actions::{compare_ref, describe_action, with_verdict, ActionContext};
use crate::model::drafts::{create_key, Drafts};
use crate::model::facts::draft_notice;
use crate::model::text::failure;
use crate::wire::{
    BranchInfo, CreateAction, GitHubRemoteOption, PrAction, PrDraftSuggestion, PrPreflightReport,
    PrTemplateInfo, PrTriageReport, PushDestination,
};

const LATE: &str =
    "The branch or the text changed while this was being drafted, so the draft was not used.";
const PAUSE: Duration = Duration::from_millis(200);
const MOST_BRANCHES: usize = 60;
const BUSY: &str = "The pull request is being opened";

/// What the form needs to know of the checkout.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Place {
    /// The repository the pull request goes to, as the host checks it.
    pub repository: String,
    pub branch: Option<String>,
    pub unpublished: bool,
    pub remotes: Vec<GitHubRemoteOption>,
    pub default_base: String,
}

fn blocked(report: &PrPreflightReport) -> bool {
    report.verdict == "blocked"
        || report.mergeability.state == "conflict"
        || report.ci_note.status == "failed"
}

struct Fields {
    title: Entity<TextField>,
    body: Entity<TextField>,
    head: Entity<TextField>,
    base: Entity<TextField>,
    reviewers: Entity<TextField>,
    labels: Entity<TextField>,
    assignees: Entity<TextField>,
    reason: Entity<TextField>,
}

pub struct CreateForm {
    desk: Desk<Self>,
    place: Place,
    fields: Fields,
    draft: bool,
    push_first: bool,
    /// The description was typed or drafted, so nothing replaces it unasked.
    edited: bool,
    /// Ignores what the form itself writes into the description.
    filling: bool,
    branches: Vec<BranchInfo>,
    templates: Vec<PrTemplateInfo>,
    template: String,
    busy: bool,
    drafting: Option<&'static str>,
    said: Option<String>,
    problem: Option<Problem>,
    preflight: Load<PrPreflightReport>,
    preflight_turn: Turn,
    override_preflight: bool,
    triage: Load<PrTriageReport>,
    triage_turn: Turn,
    wait_turn: Turn,
    _heard: Vec<Subscription>,
}

impl EventEmitter<Word> for CreateForm {}

impl Seat for CreateForm {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

/// What the person asked a draft for.
#[derive(Clone, PartialEq)]
struct Asked {
    head: String,
    base: String,
    title: String,
    body: String,
    edited: bool,
}

impl CreateForm {
    pub fn new(link: Link, place: Place, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let saved = Drafts(link.prefs.clone())
            .get(&create_key(
                &link.repo,
                place.branch.as_deref().unwrap_or_default(),
            ))
            .unwrap_or_default();
        let word = |name: &str| saved[name].as_str().unwrap_or_default().to_string();
        let names = |name: &str| {
            let list = saved[name].as_array().into_iter().flatten();
            let list: Vec<&str> = list.filter_map(Value::as_str).collect();
            list.join(", ")
        };
        let or = |text: String, other: &str| if text.is_empty() { other.into() } else { text };
        let head = or(word("head"), place.branch.as_deref().unwrap_or_default());
        let base = or(word("base"), &place.default_base);
        let mut field = |id: &'static str, label: &'static str, hint: &'static str, text: &str| {
            cx.new(|cx| {
                let field = TextField::new(id, label, cx).placeholder(hint);
                match id {
                    "create-body" => field.multiline(4, 16).with_text(text),
                    _ => field.with_text(text),
                }
            })
        };
        let fields = Fields {
            title: field(
                "create-title",
                "Pull request title",
                "Title",
                &word("title"),
            ),
            body: field(
                "create-body",
                "Pull request description",
                "Description",
                &word("body"),
            ),
            head: field("create-head", "Head branch", "Head branch", &head),
            base: field("create-base", "Base branch", "Base branch", &base),
            reviewers: field(
                "create-reviewers",
                "Reviewers",
                "Reviewers (comma-separated)",
                &names("reviewers"),
            ),
            labels: field(
                "create-labels",
                "Labels",
                "Labels (comma-separated)",
                &names("labels"),
            ),
            assignees: field(
                "create-assignees",
                "Assignees",
                "Assignees (comma-separated)",
                &names("assignees"),
            ),
            reason: field(
                "create-reason",
                "Preflight override reason",
                "Override reason (optional)",
                "",
            ),
        };
        let mut heard = Vec::new();
        for (at, field) in [
            &fields.title,
            &fields.reviewers,
            &fields.labels,
            &fields.assignees,
        ]
        .into_iter()
        .enumerate()
        {
            heard.push(hear(
                field,
                window,
                cx,
                |this: &mut Self, _, cx| this.keep(cx),
                move |this, window, cx| {
                    if at == 0 {
                        this.submit(window, cx);
                    }
                },
            ));
        }
        heard.push(hear(
            &fields.body,
            window,
            cx,
            |this: &mut Self, _, cx| {
                this.edited |= !std::mem::take(&mut this.filling);
                this.keep(cx);
            },
            |this, window, cx| this.submit(window, cx),
        ));
        for field in [&fields.head, &fields.base] {
            heard.push(
                cx.subscribe_in(field, window, |this: &mut Self, _, event, window, cx| {
                    if matches!(event, waylode_gpui_views::kit::TextFieldEvent::Changed) {
                        this.keep(cx);
                        this.compare(window, cx);
                        cx.notify();
                    }
                }),
            );
        }
        window.focus(&fields.title.focus_handle(cx), cx);
        let edited = !word("body").is_empty();
        let mut form = Self {
            desk: Desk::new(link),
            place,
            fields,
            draft: saved["draft"].as_bool().unwrap_or(false),
            push_first: saved["pushIfMissing"].as_bool().unwrap_or(true),
            edited,
            filling: false,
            branches: Vec::new(),
            templates: Vec::new(),
            template: String::new(),
            busy: false,
            drafting: None,
            said: None,
            problem: None,
            preflight: Load::Idle,
            preflight_turn: Turn::default(),
            override_preflight: false,
            triage: Load::Idle,
            triage_turn: Turn::default(),
            wait_turn: Turn::default(),
            _heard: heard,
        };
        // Without them the fields still take any name.
        form.read(
            cx,
            |link| link.backend.branches(&link.repo),
            |this, answer, _| this.branches = answer.unwrap_or_default(),
        );
        form.read(
            cx,
            |link| link.backend.pr_templates(&link.repo),
            |this, answer, cx| {
                this.templates = answer.unwrap_or_default();
                let empty = this.text(&this.fields.body, cx).trim().is_empty();
                if let Some(first) = this.templates.first().cloned().filter(|_| empty) {
                    if !this.edited {
                        this.use_template(&first, cx);
                    }
                }
            },
        );
        form.compare(window, cx);
        form
    }

    /// The branches GitHub and the checkout have may have changed.
    pub fn set_place(&mut self, place: Place, cx: &mut Context<Self>) {
        if self.place != place && self.place.branch == place.branch {
            self.place = place;
            cx.notify();
        }
    }

    pub fn is_busy(&self) -> bool {
        self.busy
    }

    fn text(&self, field: &Entity<TextField>, cx: &Context<Self>) -> String {
        field_text(field, cx)
    }

    fn head(&self, cx: &Context<Self>) -> String {
        let head = self.text(&self.fields.head, cx).trim().to_string();
        if head.is_empty() {
            self.place.branch.clone().unwrap_or_default()
        } else {
            head
        }
    }

    fn base(&self, cx: &Context<Self>) -> String {
        self.text(&self.fields.base, cx).trim().to_string()
    }

    /// Keeps what is typed until the pull request is open.
    fn keep(&mut self, cx: &mut Context<Self>) {
        let f = &self.fields;
        let branch = self.place.branch.clone().unwrap_or_default();
        let (title, body) = (self.text(&f.title, cx), self.text(&f.body, cx));
        let base = self.text(&f.base, cx);
        let head = self.text(&f.head, cx).trim().to_string();
        let own_head = !head.is_empty() && head != branch;
        let mut draft = json!({
            "kind": "pr-create",
            "title": title,
            "body": body,
            "base": base,
            "draft": self.draft,
            "pushIfMissing": self.push_first,
        });
        if own_head {
            draft["head"] = json!(head);
        }
        let mut any = own_head
            || !title.is_empty()
            || (!body.is_empty() && self.edited)
            || base != self.place.default_base
            || self.draft;
        for (name, field) in [
            ("reviewers", &f.reviewers),
            ("labels", &f.labels),
            ("assignees", &f.assignees),
        ] {
            let list = split_names(&self.text(field, cx));
            if !list.is_empty() {
                draft[name] = json!(list);
                any = true;
            }
        }
        let key = create_key(&self.desk.link.repo, &branch);
        let drafts = Drafts(self.desk.link.prefs.clone());
        if let Some(why) = drafts.set(&key, any.then_some(draft)) {
            self.problem = Some(why.into());
        }
    }

    fn write(&mut self, title: Option<&str>, body: &str, cx: &mut Context<Self>) {
        if let Some(title) = title {
            self.fields
                .title
                .update(cx, |field, cx| field.set_text(title, cx));
        }
        self.filling = self.text(&self.fields.body, cx) != body;
        self.fields
            .body
            .update(cx, |field, cx| field.set_text(body, cx));
        cx.notify();
    }

    fn use_template(&mut self, template: &PrTemplateInfo, cx: &mut Context<Self>) {
        self.template = template.path.clone();
        self.edited = false;
        self.write(None, &template.content, cx);
    }

    fn pick_template(&mut self, path: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chosen) = self.templates.iter().find(|t| t.path == path).cloned() else {
            return;
        };
        let body = self.text(&self.fields.body, cx);
        let ask = self.edited && !body.trim().is_empty() && body != chosen.content;
        let question = crate::model::runs::Question {
            title: "Replace pull request description?".into(),
            message: format!(
                "Loading template \"{}\" will replace your current description text.",
                chosen.name
            ),
            confirm: "Load template".into(),
            destructive: false,
        };
        if !ask {
            self.use_template(&chosen, cx);
            return;
        }
        self.confirm(question, window, cx, move |this, yes, _, cx| {
            if yes {
                this.use_template(&chosen, cx);
            }
        });
    }

    fn asked(&self, cx: &Context<Self>) -> Asked {
        Asked {
            head: self.head(cx),
            base: self.base(cx),
            title: self.text(&self.fields.title, cx),
            body: self.text(&self.fields.body, cx),
            edited: self.edited,
        }
    }

    /// Whether a draft asked for then still answers what is on screen. A
    /// template that came meanwhile does not count as typing.
    fn still(&self, asked: &Asked, cx: &Context<Self>) -> bool {
        let now = self.asked(cx);
        let body = now.body == asked.body || (!now.edited && asked.body.trim().is_empty());
        body && now.head == asked.head
            && now.base == asked.base
            && now.title == asked.title
            && now.edited == asked.edited
    }

    fn can_compare(&self, cx: &Context<Self>) -> bool {
        let (head, base) = (self.head(cx), self.base(cx));
        !head.is_empty() && !base.is_empty() && head != base
    }

    fn draft_text(&mut self, by_model: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy || self.drafting.is_some() || !self.can_compare(cx) {
            return;
        }
        let asked = self.asked(cx);
        let verb = if by_model {
            "Generate with AI"
        } else {
            "Fill from commits"
        };
        if !self.edited && asked.title.trim().is_empty() {
            self.ask_draft(by_model, asked, cx);
            return;
        }
        let question = crate::model::runs::Question {
            title: format!("{verb}?"),
            message: "Your current pull request title and description will be replaced.".into(),
            confirm: "Replace draft".into(),
            destructive: false,
        };
        self.confirm(question, window, cx, move |this, yes, _, cx| {
            if yes && this.still(&asked, cx) {
                this.ask_draft(by_model, asked, cx);
            }
        });
    }

    fn ask_draft(&mut self, by_model: bool, asked: Asked, cx: &mut Context<Self>) {
        self.drafting = Some(if by_model { "ai" } else { "commits" });
        self.said = None;
        self.problem = None;
        let (base, head) = (asked.base.clone(), asked.head.clone());
        self.read(
            cx,
            move |link| {
                let (b, repo) = (&link.backend, &link.repo);
                if by_model {
                    return b
                        .generate_pr_draft(repo, &base, &head)
                        .map_err(|why| failure("generate", "pull request draft with AI", &why));
                }
                b.pr_fill_from_commits(repo, &base, &head)
                    .map_err(|why| failure("fill", "from local commits", &why))
            },
            move |this, answer: Result<PrDraftSuggestion, String>, cx| {
                this.drafting = None;
                let still = this.still(&asked, cx);
                match answer {
                    Ok(_) if !still => this.said = Some(LATE.into()),
                    Ok(draft) => {
                        this.edited = true;
                        this.write(Some(&draft.title), &draft.body, cx);
                        this.said = Some(draft_notice(&draft, by_model));
                    }
                    Err(why) if still => this.problem = Some(why.into()),
                    Err(_) => {}
                }
            },
        );
        cx.notify();
    }

    /// The branches changed: what was said of the old ones goes, and both are
    /// read again once the typing stops.
    fn compare(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.wait_turn.next();
        self.preflight_turn.next();
        self.triage_turn.next();
        self.preflight = Load::Idle;
        self.triage = Load::Idle;
        self.override_preflight = false;
        self.fields
            .reason
            .update(cx, |field, cx| field.set_text("", cx));
        if self.head(cx).is_empty() || self.base(cx).is_empty() {
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(PAUSE).await;
            // An error here means that the form is gone.
            let _ = this.update_in(cx, |this, window, cx| {
                if this.wait_turn.is_current(turn) && !this.busy {
                    this.read_preflight(false, window, cx);
                    this.read_triage(cx);
                }
            });
        })
        .detach();
    }

    fn read_preflight(&mut self, submit: bool, window: &mut Window, cx: &mut Context<Self>) {
        let (base, head) = (self.base(cx), self.head(cx));
        if base.is_empty() || head.is_empty() {
            return;
        }
        let turn = self.preflight_turn.next();
        self.preflight.start();
        self.read_in(
            window,
            cx,
            move |link| {
                let (base, head) = (Some(base.as_str()), Some(head.as_str()));
                let read = link.backend.preflight(&link.repo, None, base, head);
                read.map_err(|why| failure("run preflight for", head.unwrap_or_default(), &why))
            },
            move |this, answer, window, cx| {
                let current = this.preflight_turn.is_current(turn);
                if current {
                    this.preflight.finish(answer);
                }
                if submit {
                    this.checked(window, cx);
                }
            },
        );
        cx.notify();
    }

    fn read_triage(&mut self, cx: &mut Context<Self>) {
        if !self.can_compare(cx) {
            return;
        }
        let (base, head) = (self.base(cx), self.head(cx));
        let turn = self.triage_turn.next();
        self.triage.start();
        self.read(
            cx,
            move |link| {
                let read = link
                    .backend
                    .triage(&link.repo, None, &base, &head, None, None);
                read.map_err(|why| failure("triage", &format!("{head} → {base}"), &why))
            },
            move |this, answer, _| {
                if this.triage_turn.is_current(turn) {
                    this.triage.finish(answer);
                }
            },
        );
        cx.notify();
    }

    /// The branch is only on this computer.
    fn unpublished(&self, cx: &Context<Self>) -> bool {
        let head = self.head(cx);
        if head.is_empty() {
            return false;
        }
        if self.place.branch.as_ref() == Some(&head) {
            return self.place.unpublished;
        }
        let mut local = self.branches.iter().filter(|b| !b.is_remote);
        local.find(|b| b.name == head).is_some_and(|branch| {
            branch.is_gone || branch.upstream.as_ref().is_none_or(String::is_empty)
        })
    }

    fn not_ready(&self, cx: &Context<Self>) -> Option<&'static str> {
        let (head, base) = (self.head(cx), self.base(cx));
        if self.busy {
            Some(BUSY)
        } else if self.text(&self.fields.title, cx).trim().is_empty() {
            Some("The pull request needs a title")
        } else if head.is_empty() || base.is_empty() {
            Some("Name the head and the base branch")
        } else if head == base {
            Some("The head and the base are the same branch")
        } else {
            None
        }
    }

    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.not_ready(cx).is_some() {
            return;
        }
        self.busy = true;
        self.problem = None;
        cx.notify();
        if matches!(self.preflight, Load::Ready(_)) {
            self.checked(window, cx);
        } else {
            self.read_preflight(true, window, cx);
        }
    }

    /// The preflight was read or cannot be: find where to push, then ask.
    fn checked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let report = self.preflight.value();
        if let Some(report) = report.filter(|r| blocked(r) && !self.override_preflight) {
            let why = if report.blockers.is_empty() {
                "local preflight policy gate refused PR creation".to_string()
            } else {
                report.blockers.join("; ")
            };
            self.stop(format!("Preflight blocked PR creation: {why}. Resolve blockers or check \"Override preflight\"."));
            return;
        }
        if !(self.unpublished(cx) && self.push_first) {
            self.ask_open(None, window, cx);
            return;
        }
        let branch = self.head(cx);
        self.read_in(
            window,
            cx,
            move |link| {
                let found = link.backend.push_destination(&link.repo, &branch, None);
                found.map_err(|why| {
                    let text = failure("find where to push", &branch, &why);
                    format!("{text} Nothing was pushed.")
                })
            },
            |this, answer, window, cx| match answer {
                Ok(to) => this.ask_open(Some(to), window, cx),
                Err(why) => this.stop(why),
            },
        );
    }

    fn stop(&mut self, why: impl Into<Problem>) {
        self.busy = false;
        self.problem = Some(why.into());
    }

    fn ask_open(
        &mut self,
        push_to: Option<PushDestination>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let f = &self.fields;
        let reason = self.text(&f.reason, cx).trim().to_string();
        let branch = self.head(cx);
        let create = CreateAction {
            title: self.text(&f.title, cx),
            body: self.text(&f.body, cx),
            base: self.base(cx),
            draft: self.draft,
            override_preflight: self.override_preflight,
            override_reason: (self.override_preflight && !reason.is_empty()).then_some(reason),
            head: Some(branch.clone()),
            head_remote: push_to.as_ref().map(|to| to.remote.clone()),
            reviewers: split_names(&self.text(&f.reviewers, cx)),
            labels: split_names(&self.text(&f.labels, cx)),
            assignees: split_names(&self.text(&f.assignees, cx)),
        };
        let action = PrAction::Create(create);
        let repository = self.place.repository.clone();
        let context = ActionContext {
            pr: None,
            head_branch: Some(&branch),
            push_to: push_to.as_ref(),
        };
        let Some(question) = describe_action(&action, &repository, &context) else {
            self.stop(NO_QUESTION.to_string());
            return;
        };
        let remote = push_to.as_ref().map_or("", |to| to.remote.as_str());
        let compare = compare_ref(&branch, &self.place.remotes, remote);
        self.confirm(question, window, cx, move |this, yes, window, cx| {
            if !yes {
                this.busy = false;
                return;
            }
            this.read_in(
                window,
                cx,
                move |link| {
                    let (b, repo) = (&link.backend, &link.repo);
                    let refused =
                        |error| action_problem(&action, &repository, compare.as_deref(), error);
                    if let Some(to) = &push_to {
                        // What GitHub or Manvi would refuse is refused before
                        // the branch is public.
                        b.pr_create_check(repo, &action, &repository, false)
                            .map_err(&refused)?;
                        b.push(repo, &branch, to).map_err(|why| {
                            let text = failure("push", &branch, &why);
                            Problem::from(format!("{text} No pull request was opened."))
                        })?;
                    }
                    let sent = b.pr_action(repo, &action, &repository).map_err(&refused)?;
                    let said = match sent.output.as_str() {
                        "" => "Pull request opened.",
                        said => said,
                    };
                    Ok(with_verdict(said, &sent.policy))
                },
                |this, answer: Result<String, Problem>, _, cx| match answer {
                    Ok(said) => {
                        this.forget();
                        cx.emit(Word::Changed(said));
                        cx.emit(Word::Close);
                    }
                    Err(why) => this.stop(why),
                },
            );
        });
    }

    fn forget(&mut self) {
        let branch = self.place.branch.as_deref().unwrap_or_default();
        let key = create_key(&self.desk.link.repo, branch);
        Drafts(self.desk.link.prefs.clone()).set(&key, None);
    }

    pub fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let body = self.text(&self.fields.body, cx);
        let dirty = !self.text(&self.fields.title, cx).trim().is_empty()
            || (self.edited && !body.trim().is_empty());
        self.discard(
            dirty,
            "Discard pull request draft?",
            "Your unsaved pull request title and description will be discarded.",
            "Discard draft",
            window,
            cx,
            |this, _, cx| {
                this.forget();
                cx.emit(Word::Close);
            },
        );
    }

    // Drawing.

    /// Opens the branches whose names hold what is typed.
    fn branch_menu(
        &self,
        id: &'static str,
        name: &'static str,
        for_head: bool,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<Div> {
        let none = self.branches.is_empty();
        let off = self
            .busy
            .then_some(BUSY)
            .or(none.then_some("The branches were not read"));
        select(id, name, "…", off, theme, cx, move |this: &mut Self| {
            let mut names: Vec<String> = Vec::new();
            if !for_head {
                names.push(this.place.default_base.clone());
            }
            for branch in &this.branches {
                let name = if !branch.is_remote {
                    branch.name.clone()
                } else if for_head {
                    continue;
                } else {
                    let short = branch.name.strip_prefix("origin/");
                    short.unwrap_or(&branch.name).to_string()
                };
                if !name.is_empty() && name != "HEAD" && !names.contains(&name) {
                    names.push(name);
                }
            }
            names.truncate(MOST_BRANCHES);
            let rows = names.into_iter().map(|name| {
                pick(name.clone(), None, move |this: &mut Self, _, cx| {
                    let field = if for_head {
                        &this.fields.head
                    } else {
                        &this.fields.base
                    };
                    field.update(cx, |field, cx| field.set_text(&name, cx));
                })
            });
            rows.collect()
        })
    }

    fn preflight_card(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let reading = self.preflight.is_loading();
        let (label, off) = match (reading, self.busy) {
            (true, _) => ("Checking…", Some("The preflight is running")),
            (_, true) => ("Re-run", Some(BUSY)),
            _ => ("Re-run", None),
        };
        let report = self.preflight.value();
        let mut card = panel(theme).child(
            line()
                .child(section_title("Local Preflight"))
                .children(report.map(|report| {
                    let tone = match report.verdict.as_str() {
                        "ready" => Tone::Ok,
                        "blocked" => Tone::Danger,
                        "warn" => Tone::Warn,
                        _ => Tone::Neutral,
                    };
                    chip(report.verdict.clone(), tone, theme)
                }))
                .child(div().flex_1())
                .child(press(
                    "create-preflight",
                    label,
                    Tone::Neutral,
                    off,
                    theme,
                    cx,
                    |this: &mut Self, window, cx| this.read_preflight(false, window, cx),
                )),
        );
        if let Some(why) = self.preflight.error() {
            return card.child(notice(
                "create-preflight-failed",
                why.to_string(),
                Tone::Danger,
                theme,
            ));
        }
        if let Some(report) = report {
            let tree = if report.working_tree_clean {
                "clean".to_string()
            } else {
                format!("{} dirty", report.dirty_files_count)
            };
            let facts = [
                format!("tree: {tree}"),
                format!("local CI note: {}", report.ci_note.status),
                format!("merge-tree: {}", report.mergeability.state),
            ];
            let bullet = |text: &String, ink| div().text_color(ink).child(format!("• {text}"));
            card = card
                .child(
                    line()
                        .gap(px(12.))
                        .children(facts.into_iter().map(|fact| caption(fact, theme))),
                )
                .children(report.blockers.iter().map(|t| bullet(t, theme.danger)))
                .children(report.warnings.iter().map(|t| bullet(t, theme.warn)));
        } else if reading {
            card = card.child(caption("Running local preflight…", theme));
        }
        card
    }

    fn triage_card(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let reading = self.triage.is_loading();
        let (label, off) = match (reading, self.busy) {
            (true, _) => ("Checking…", Some("The triage is running")),
            (_, true) => ("Rescan", Some(BUSY)),
            _ => ("Rescan", None),
        };
        let report = self.triage.value();
        let mut head = line().child(section_title("Local branch triage"));
        if let Some(report) = report {
            let risk = &report.deterministic_risk;
            let advice = report.advisor.advisory_label.as_ref();
            head = head
                .child(chip(format!("{risk} risk"), risk_tone(risk), theme))
                .children(advice.map(|label| chip(format!("Lappi: {label}"), Tone::Info, theme)));
        } else if reading {
            head = head.child(caption("Checking local diff and collisions…", theme));
        }
        let card = panel(theme).child(head.child(div().flex_1()).child(press(
            "create-triage",
            label,
            Tone::Neutral,
            off,
            theme,
            cx,
            |this: &mut Self, _, cx| this.read_triage(cx),
        )));
        if let Some(why) = self.triage.error() {
            return card.child(notice(
                "create-triage-failed",
                why.to_string(),
                Tone::Muted,
                theme,
            ));
        }
        let Some(report) = report else { return card };
        let s = |count: u64| if count == 1 { "" } else { "s" };
        let (diff, stack) = (&report.diff, report.stack_conflicts.conflicting_prs);
        let impact = if report.impact.available {
            let files = report.impact.total_impacted_files;
            format!("Impact: {files} file{}", s(files))
        } else {
            "Impact: unavailable locally".into()
        };
        let facts = [
            format!(
                "Diff: {} file{} (+{} −{})",
                diff.file_count,
                s(diff.file_count),
                diff.additions,
                diff.deletions
            ),
            format!(
                "Worktree collisions: {}",
                report.collisions.overlapping_pr_files
            ),
            format!("Stack overlap: {stack} PR{}", s(stack)),
            impact,
        ];
        card.child(
            line()
                .gap(px(12.))
                .children(facts.into_iter().map(|fact| caption(fact, theme))),
        )
        .children(report.reasons.iter().map(|why| caption(why.clone(), theme)))
    }
}

const NO_QUESTION: &str = "This change cannot be described, so it was not sent.";

impl Render for CreateForm {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let theme = &theme;
        let problem = self
            .problem
            .clone()
            .map(|why| problem_notice("create-failed", &why, theme, cx));
        let out = panel(theme).id("create-form");
        let local = self.branches.iter().any(|branch| !branch.is_remote);
        if self.place.branch.is_none() && !local {
            return out
                .child(notice(
                    "create-detached",
                    "HEAD is detached. Check out a branch to open a pull request from it.",
                    Tone::Warn,
                    theme,
                ))
                .child(line().justify_end().child(press(
                    "create-cancel",
                    "Cancel",
                    Tone::Neutral,
                    None,
                    theme,
                    cx,
                    |this: &mut Self, window, cx| this.cancel(window, cx),
                )))
                .children(problem);
        }
        let can = self.can_compare(cx);
        let draft_off = if self.busy {
            Some(BUSY)
        } else if self.drafting.is_some() {
            Some("A draft is being written")
        } else {
            (!can).then_some("Name two different branches first")
        };
        let busy_off = self.busy.then_some(BUSY);
        let (by_commits, by_model) = match self.drafting {
            Some("ai") => ("Fill from commits", "Generating…"),
            Some(_) => ("Filling…", "Generate with AI"),
            None => ("Fill from commits", "Generate with AI"),
        };
        let templates = (self.templates.len() > 1).then(|| {
            let shown = self.templates.iter().find(|t| t.path == self.template);
            let shown = shown.map_or("Template".to_string(), |t| t.name.clone());
            select(
                "create-template",
                "Pull request template",
                shown,
                busy_off,
                theme,
                cx,
                |this: &mut Self| {
                    let rows = this.templates.iter().map(|template| {
                        let path = template.path.clone();
                        let on = path == this.template;
                        pick(
                            template.name.clone(),
                            Some(on),
                            move |this: &mut Self, window, cx| {
                                this.pick_template(&path, window, cx)
                            },
                        )
                    });
                    rows.collect()
                },
            )
        });
        let unpublished = self.unpublished(cx);
        let (head, push_first) = (self.head(cx), self.push_first);
        let (draft, over) = (self.draft, self.override_preflight);
        let held = self.preflight.value().is_some_and(blocked);
        let open = if unpublished && push_first {
            "Push and open pull request…"
        } else {
            "Open pull request…"
        };
        let off = self.not_ready(cx);
        let f = &self.fields;
        let wide = |field: &Entity<TextField>| div().w(px(170.)).child(field.clone());
        let third = |field: &Entity<TextField>| div().flex_1().min_w(px(150.)).child(field.clone());
        out.child(
            line()
                .child(wide(&f.head))
                .child(self.branch_menu("create-heads", "Head branches", true, theme, cx))
                .child("→")
                .child(wide(&f.base))
                .child(self.branch_menu("create-bases", "Base branches", false, theme, cx))
                .children(templates)
                .child(div().flex_1())
                .child(press(
                    "create-fill",
                    by_commits,
                    Tone::Neutral,
                    draft_off,
                    theme,
                    cx,
                    |this: &mut Self, window, cx| this.draft_text(false, window, cx),
                ))
                .child(press(
                    "create-generate",
                    by_model,
                    Tone::Neutral,
                    draft_off,
                    theme,
                    cx,
                    |this: &mut Self, window, cx| this.draft_text(true, window, cx),
                )),
        )
        .children(
            self.said
                .clone()
                .map(|said| notice("create-said", said, Tone::Info, theme)),
        )
        .when(unpublished, |this| {
            this.child(
                notice(
                    "create-unpublished",
                    format!("{head} does not track an existing remote branch."),
                    Tone::Info,
                    theme,
                )
                .child(
                    checkbox(
                        "create-push",
                        "Push it before opening the pull request",
                        Some(push_first),
                        theme,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        if !this.busy {
                            this.push_first = !push_first;
                            this.keep(cx);
                            cx.notify();
                        }
                    })),
                ),
            )
        })
        .child(f.title.clone())
        .child(f.body.clone())
        .child(
            line()
                .child(third(&f.reviewers))
                .child(third(&f.labels))
                .child(third(&f.assignees)),
        )
        .child(self.preflight_card(theme, cx))
        .when(can, |this| this.child(self.triage_card(theme, cx)))
        .child(
            line()
                .child(
                    checkbox("create-draft", "draft", Some(draft), theme).on_click(cx.listener(
                        move |this, _, _, cx| {
                            if !this.busy {
                                this.draft = !draft;
                                this.keep(cx);
                                cx.notify();
                            }
                        },
                    )),
                )
                .when(held, |this| {
                    this.child(
                        checkbox("create-override", "override preflight", Some(over), theme)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.busy {
                                    this.override_preflight = !over;
                                    cx.notify();
                                }
                            })),
                    )
                    .when(over, |this| this.child(wide(&f.reason)))
                })
                .child(div().flex_1())
                .child(press(
                    "create-cancel",
                    "Cancel",
                    Tone::Neutral,
                    busy_off,
                    theme,
                    cx,
                    |this: &mut Self, window, cx| this.cancel(window, cx),
                ))
                .child(press(
                    "create-open",
                    open,
                    Tone::Primary,
                    off,
                    theme,
                    cx,
                    |this: &mut Self, window, cx| this.submit(window, cx),
                )),
        )
        .children(problem)
        .children(self.desk.draw())
    }
}
