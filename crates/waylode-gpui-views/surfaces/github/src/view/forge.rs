// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Merge requests of GitLab and Bitbucket, and issues brought over from Linear
//! and Jira.

use std::collections::HashSet;

use gpui::{
    div, prelude::*, px, App, Context, Div, Entity, EventEmitter, FocusHandle, Focusable, Window,
};
use waylode_gpui_views::kit::dialog::{self, frame};
use waylode_gpui_views::kit::widgets::{
    caption, checkbox, chip, icon_button, list_row, notice, segment, segments, Tone,
};
use waylode_gpui_views::kit::{Icon, TextField, Theme};

use super::desk::{field_text, pick, press, select, Desk, Link, Seat, Word};
use super::parts::{column, line, page_button, panel, section_title};
use crate::model::actions::with_verdict;
use crate::model::forge::{count, import, kind_label, pr_noun};
use crate::model::runs::Question;
use crate::wire::{
    ForgeKind, ForgeNoteReceipt, ForgeRepoRef, GitHubContext, WorkbenchImportedTask,
};

const KINDS: [ForgeKind; 3] = [ForgeKind::GitLab, ForgeKind::Bitbucket, ForgeKind::GitHub];
const BUSY: &str = "A request is running";
const MOST: u32 = 50;

struct Fields {
    host: Entity<TextField>,
    path: Entity<TextField>,
    note: Entity<TextField>,
    team: Entity<TextField>,
    site: Entity<TextField>,
    jql: Entity<TextField>,
    email: Entity<TextField>,
    limit: Entity<TextField>,
}

pub struct ForgeModal {
    desk: Desk<Self>,
    focus: FocusHandle,
    trackers: bool,
    busy: bool,
    error: Option<String>,
    said: Option<String>,
    kind: ForgeKind,
    fields: Fields,
    found: Option<(ForgeRepoRef, GitHubContext)>,
    picked: Option<u64>,
    receipt: Option<ForgeNoteReceipt>,
    jira: bool,
    issues: Vec<WorkbenchImportedTask>,
    chosen: HashSet<String>,
}

impl EventEmitter<Word> for ForgeModal {}

impl Seat for ForgeModal {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl Focusable for ForgeModal {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ForgeModal {
    pub fn new(link: Link, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let field = |id: &'static str,
                     label: &'static str,
                     hint: &'static str,
                     text: &'static str,
                     cx: &mut Context<Self>| {
            let field = cx.new(|cx| {
                let field = TextField::new(id, label, cx).placeholder(hint);
                match id {
                    "forge-note" => field.multiline(3, 10),
                    _ => field.with_text(text),
                }
            });
            cx.observe(&field, |_, _, cx| cx.notify()).detach();
            field
        };
        let fields = Fields {
            host: field(
                "forge-host",
                "Forge host",
                "Host (gitlab.com)",
                "gitlab.com",
                cx,
            ),
            path: field("forge-path", "Forge repository path", "owner/repo", "", cx),
            note: field(
                "forge-note",
                "Review note body",
                "Write a review note…",
                "",
                cx,
            ),
            team: field(
                "forge-team",
                "Linear team key",
                "Linear team key (optional, e.g. ENG)",
                "",
                cx,
            ),
            site: field(
                "forge-site",
                "Jira site URL",
                "https://org.atlassian.net",
                "",
                cx,
            ),
            jql: field(
                "forge-jql",
                "Jira JQL",
                "JQL query",
                "ORDER BY updated DESC",
                cx,
            ),
            email: field(
                "forge-email",
                "Jira email",
                "Atlassian email (optional)",
                "",
                cx,
            ),
            limit: field("forge-limit", "Limit", "20", "20", cx),
        };
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut modal = Self {
            desk: Desk::new(link),
            focus,
            trackers: false,
            busy: false,
            error: None,
            said: None,
            kind: ForgeKind::GitLab,
            fields,
            found: None,
            picked: None,
            receipt: None,
            jira: false,
            issues: Vec::new(),
            chosen: HashSet::new(),
        };
        modal.discover(cx);
        modal
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        self.error = None;
        self.said = None;
        cx.notify();
    }

    fn show(&mut self, forge: ForgeRepoRef, context: GitHubContext) {
        self.picked = context.pull_requests.first().map(|pr| pr.number);
        self.receipt = None;
        self.found = Some((forge, context));
    }

    fn discover(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.start(cx);
        self.read(
            cx,
            |link| {
                let Some(forge) = link.backend.forge_discover(&link.repo)? else {
                    return Ok(None);
                };
                let context = match forge.kind {
                    ForgeKind::GitHub => None,
                    _ => Some(link.backend.forge_context(&forge)),
                };
                Ok(Some((forge, context)))
            },
            |this, answer: Result<_, String>, cx| {
                this.busy = false;
                match answer {
                    Ok(Some((forge, context))) => {
                        this.kind = forge.kind;
                        for (field, text) in [
                            (&this.fields.host, &forge.host),
                            (&this.fields.path, &forge.full_path),
                        ] {
                            field.update(cx, |field, cx| field.set_text(text, cx));
                        }
                        match context {
                            Some(Ok(context)) => this.show(forge, context),
                            Some(Err(why)) => this.error = Some(why),
                            None => {}
                        }
                    }
                    Ok(None) => {
                        this.said = Some("This repository has no remote on a known forge.".into())
                    }
                    Err(why) => this.error = Some(why),
                }
            },
        );
    }

    /// The repository the fields name.
    fn named(&self, cx: &Context<Self>) -> Option<ForgeRepoRef> {
        let path = field_text(&self.fields.path, cx).trim().to_string();
        let parts: Vec<&str> = path.split('/').filter(|part| !part.is_empty()).collect();
        let (name, owner) = parts.split_last()?;
        let owner = owner.join("/");
        let host = field_text(&self.fields.host, cx).trim().to_string();
        Some(ForgeRepoRef {
            kind: self.kind,
            host: match (host.as_str(), self.kind) {
                ("", ForgeKind::Bitbucket) => "bitbucket.org".into(),
                ("", ForgeKind::GitHub) => "github.com".into(),
                ("", ForgeKind::GitLab) => "gitlab.com".into(),
                _ => host,
            },
            owner: if owner.is_empty() {
                name.to_string()
            } else {
                owner
            },
            name: name.to_string(),
            full_path: parts.join("/"),
        })
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(forge) = self.named(cx) else {
            self.error =
                Some("Enter a GitLab or Bitbucket repository path (e.g. group/repo).".into());
            cx.notify();
            return;
        };
        self.start(cx);
        let wanted = forge.clone();
        self.read(
            cx,
            move |link| link.backend.forge_context(&wanted),
            move |this, answer, _| {
                this.busy = false;
                match answer {
                    Ok(context) => {
                        let (prs, runs) = (&context.pull_requests, &context.workflow_runs);
                        this.said = Some(format!(
                            "Loaded {} {}(s) and {} pipeline(s) from {}.",
                            count(prs.len(), context.prs_truncated),
                            pr_noun(forge.kind),
                            count(runs.len(), context.runs_truncated),
                            kind_label(forge.kind)
                        ));
                        this.show(forge, context);
                    }
                    Err(why) => this.error = Some(why),
                }
            },
        );
    }

    fn post(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let body = field_text(&self.fields.note, cx).trim().to_string();
        let (Some((forge, _)), Some(number)) = (self.found.clone(), self.picked) else {
            return;
        };
        if self.busy || body.is_empty() {
            return;
        }
        let noun = pr_noun(forge.kind);
        let question = Question {
            title: format!("Post this note on {noun} !{number}?"),
            message: format!(
                "It will be published on {} in {} under your account.",
                forge.host, forge.full_path
            ),
            confirm: "Post note".into(),
            destructive: false,
        };
        self.confirm(question, window, cx, move |this, yes, _, cx| {
            if !yes || this.busy {
                return;
            }
            this.start(cx);
            this.read(
                cx,
                move |link| {
                    let b = &link.backend;
                    b.forge_post_note(&link.repo, &forge, number, &body)
                },
                move |this, answer, cx| {
                    this.busy = false;
                    match answer {
                        Ok(done) => {
                            let id = &done.output.id;
                            let said = format!("Posted note #{id} on {noun} !{number}.");
                            this.said = Some(with_verdict(&said, &done.policy));
                            this.receipt = Some(done.output);
                            this.fields
                                .note
                                .update(cx, |field, cx| field.set_text("", cx));
                        }
                        Err(why) => this.error = Some(why),
                    }
                },
            );
        });
    }

    fn fetch(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let limit = field_text(&self.fields.limit, cx);
        let Some(limit) = limit.trim().parse().ok().filter(|n| (1..=MOST).contains(n)) else {
            self.error = Some(format!("The limit must be a number from 1 to {MOST}."));
            cx.notify();
            return;
        };
        self.start(cx);
        let text = |field: &Entity<TextField>| field_text(field, cx).trim().to_string();
        let f = &self.fields;
        let (team, site) = (text(&f.team), text(&f.site));
        let (jql, email) = (text(&f.jql), text(&f.email));
        let jira = self.jira;
        self.read(
            cx,
            move |link| {
                let some = |text: &String| (!text.is_empty()).then(|| text.clone());
                if jira {
                    let email = some(&email);
                    return link
                        .backend
                        .import_jira(&site, &jql, email.as_deref(), limit);
                }
                link.backend.import_linear(some(&team).as_deref(), limit)
            },
            move |this, answer, _| {
                this.busy = false;
                match answer {
                    Ok(issues) => {
                        let name = if jira { "Jira" } else { "Linear" };
                        this.said = Some(format!("Fetched {} issue(s) from {name}.", issues.len()));
                        this.chosen = issues.iter().map(|issue| issue.id.clone()).collect();
                        this.issues = issues;
                    }
                    Err(why) => this.error = Some(why),
                }
            },
        );
    }

    fn bring_over(&mut self, cx: &mut Context<Self>) {
        let wanted = self.issues.iter();
        let wanted = wanted.filter(|issue| self.chosen.contains(&issue.id));
        let wanted: Vec<WorkbenchImportedTask> = wanted.cloned().collect();
        if self.busy || wanted.is_empty() {
            return;
        }
        self.start(cx);
        self.read(
            cx,
            move |link| {
                let b = &link.backend;
                let board = b.register_repository(&link.repo)?;
                Ok(import(
                    &wanted,
                    &board,
                    |id| b.task_exists(id),
                    |id, draft| b.put_task(Some(id), draft).map(|_| ()),
                ))
            },
            |this, answer: Result<_, String>, _| {
                this.busy = false;
                match answer {
                    Ok(done) if done.failed.is_empty() => this.said = Some(done.summary()),
                    Ok(done) => this.error = Some(done.summary()),
                    Err(why) => this.error = Some(why),
                }
            },
        );
    }

    // Drawing.

    fn forge(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let busy = self.busy.then_some(BUSY);
        let f = &self.fields;
        let out = column().gap(px(10.)).child(
            panel(theme)
                .child(
                    line()
                        .child(section_title("Forge target"))
                        .child(div().flex_1())
                        .child(press(
                            "forge-discover",
                            "Detect from repository",
                            Tone::Neutral,
                            busy,
                            theme,
                            cx,
                            |this: &mut Self, _, cx| this.discover(cx),
                        )),
                )
                .child(
                    line()
                        .child(select(
                            "forge-kind",
                            "Forge kind",
                            kind_label(self.kind),
                            busy,
                            theme,
                            cx,
                            |this: &mut Self| {
                                let now = this.kind;
                                let rows = KINDS.into_iter().map(|kind| {
                                    pick(
                                        kind_label(kind),
                                        Some(kind == now),
                                        move |this: &mut Self, _, cx| {
                                            this.kind = kind;
                                            cx.notify();
                                        },
                                    )
                                });
                                rows.collect()
                            },
                        ))
                        .child(div().flex_1().min_w(px(140.)).child(f.host.clone()))
                        .child(div().flex_1().min_w(px(180.)).child(f.path.clone())),
                )
                .child(line().justify_end().child(press(
                    "forge-load",
                    "Load MRs & Pipelines",
                    Tone::Primary,
                    busy,
                    theme,
                    cx,
                    |this: &mut Self, _, cx| this.load(cx),
                ))),
        );
        let Some((forge, context)) = &self.found else {
            return out;
        };
        let (prs, noun) = (&context.pull_requests, pr_noun(forge.kind));
        let summary = format!(
            "{}/{} · {} open · {} issue(s) · {} pipeline(s)",
            context.owner,
            context.repo,
            count(prs.len(), context.prs_truncated),
            count(context.issues.len(), context.issues_truncated),
            count(context.workflow_runs.len(), context.runs_truncated)
        );
        let empty = field_text(&f.note, cx).trim().is_empty();
        let rows: Vec<Div> = prs
            .iter()
            .map(|pr| {
                let number = pr.number;
                let ci = match pr.ci_status.as_str() {
                    "" => "unknown",
                    status => status,
                };
                let label = format!("!{number} {}", pr.title);
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        list_row(
                            format!("forge-pr-{number}"),
                            label.clone(),
                            self.picked == Some(number),
                            theme,
                        )
                        .flex_1()
                        .child(
                            column()
                                .gap(px(1.))
                                .child(div().truncate().child(label))
                                .child(caption(
                                    format!(
                                        "{} → {} · {} · CI: {ci}",
                                        pr.head_ref, pr.base_ref, pr.state
                                    ),
                                    theme,
                                )),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.picked = Some(number);
                            cx.notify();
                        })),
                    )
                    .children(page_button(
                        format!("forge-open-{number}"),
                        format!("Open {noun} !{number} in browser"),
                        &pr.url,
                        theme,
                        cx,
                    ))
            })
            .collect();
        let target = match self.picked {
            Some(number) => format!("!{number}"),
            None => "(select one above)".into(),
        };
        let off = busy
            .or(self.picked.is_none().then_some("Select one above"))
            .or(empty.then_some("The note is empty"));
        out.child(caption(summary, theme))
            .child(
                column()
                    .id("forge-prs")
                    .max_h(px(240.))
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(
                panel(theme)
                    .child(section_title(format!(
                        "Post review note on {noun} {target}"
                    )))
                    .child(f.note.clone())
                    .child(
                        line()
                            .children(self.receipt.as_ref().map(|receipt| {
                                caption(format!("Last note #{} posted.", receipt.id), theme)
                            }))
                            .child(div().flex_1())
                            .child(press(
                                "forge-post",
                                "Post note…",
                                Tone::Primary,
                                off,
                                theme,
                                cx,
                                |this: &mut Self, window, cx| this.post(window, cx),
                            )),
                    ),
            )
    }

    fn tracker(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let (busy, jira, f) = (self.busy.then_some(BUSY), self.jira, &self.fields);
        let name = if jira { "Jira" } else { "Linear" };
        let choice = |id: &'static str, label: &'static str, to: bool, cx: &mut Context<Self>| {
            segment(id, label, jira == to, theme).on_click(cx.listener(move |this, _, _, cx| {
                this.jira = to;
                cx.notify();
            }))
        };
        let inputs = if jira {
            let third =
                |field: &Entity<TextField>| div().flex_1().min_w(px(150.)).child(field.clone());
            line()
                .child(third(&f.site))
                .child(third(&f.jql))
                .child(third(&f.email))
        } else {
            column().child(f.team.clone())
        };
        let out = column().gap(px(10.)).child(
            panel(theme)
                .child(
                    line()
                        .child(
                            segments("tracker", "Issue tracker", theme)
                                .child(choice("tracker-linear", "Linear", false, cx))
                                .child(choice("tracker-jira", "Jira", true, cx)),
                        )
                        .child(div().flex_1())
                        .child(caption("Limit", theme))
                        .child(div().w(px(64.)).child(f.limit.clone())),
                )
                .child(inputs)
                .child(line().justify_end().child(press(
                    "tracker-fetch",
                    format!("Fetch {name} issues"),
                    Tone::Primary,
                    busy,
                    theme,
                    cx,
                    |this: &mut Self, _, cx| this.fetch(cx),
                ))),
        );
        if self.issues.is_empty() {
            return out;
        }
        let none = self.chosen.is_empty().then_some("No issue is selected");
        let rows: Vec<Div> = self
            .issues
            .iter()
            .enumerate()
            .map(|(at, issue)| {
                let (id, on) = (issue.id.clone(), self.chosen.contains(&issue.id));
                let seed = &issue.outbox_seed;
                column()
                    .gap(px(2.))
                    .child(
                        checkbox(
                            format!("tracker-issue-{at}"),
                            issue.title.clone(),
                            Some(on),
                            theme,
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.chosen.remove(&id) {
                                this.chosen.insert(id.clone());
                            }
                            cx.notify();
                        })),
                    )
                    .child(
                        line()
                            .child(chip(issue.status.clone(), Tone::Neutral, theme))
                            .child(chip(issue.priority.clone(), Tone::Neutral, theme))
                            .child(caption(
                                format!("outbox: {} (confirmed={})", seed.state, seed.confirmed),
                                theme,
                            )),
                    )
            })
            .collect();
        out.child(
            line()
                .child(caption(
                    format!("{} of {} selected", self.chosen.len(), self.issues.len()),
                    theme,
                ))
                .child(div().flex_1())
                .child(press(
                    "tracker-import",
                    "Import selected onto Task Board",
                    Tone::Primary,
                    busy.or(none),
                    theme,
                    cx,
                    |this: &mut Self, _, cx| this.bring_over(cx),
                )),
        )
        .child(
            column()
                .id("tracker-issues")
                .max_h(px(280.))
                .overflow_y_scroll()
                .children(rows),
        )
    }
}

impl Render for ForgeModal {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let theme = &theme;
        let trackers = self.trackers;
        let tab = |id: &'static str, label: &'static str, to: bool, cx: &mut Context<Self>| {
            segment(id, label, trackers == to, theme).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.trackers = to;
                    cx.notify();
                },
            ))
        };
        let body = if trackers {
            self.tracker(theme, cx)
        } else {
            self.forge(theme, cx)
        };
        let room = window.viewport_size().height * 0.85;
        let content = frame(
            "forge-modal",
            "Multi-Forge & Issue Trackers",
            px(760.),
            theme,
        )
        .track_focus(&self.focus)
        .on_action(cx.listener(|this, _: &dialog::Cancel, _, cx| {
            // A request still running would end unseen.
            if !this.busy {
                cx.emit(Word::Close);
            }
        }))
        .on_mouse_down(gpui::MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .max_h(room)
        .child(
            line()
                .child(section_title("Multi-Forge & Issue Trackers").flex_1())
                .child(
                    segments("forge-tabs", "Forge or tracker source", theme)
                        .child(tab("forge-tab-forge", "GitLab / Bitbucket", false, cx))
                        .child(tab("forge-tab-trackers", "Linear / Jira", true, cx)),
                )
                .child(
                    icon_button("forge-close", Icon::X, "Close", theme)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(Word::Close))),
                ),
        )
        .children(
            self.error
                .clone()
                .map(|why| notice("forge-error", why, Tone::Danger, theme)),
        )
        .children(
            self.said
                .clone()
                .map(|said| notice("forge-said", said, Tone::Ok, theme)),
        )
        .child(
            div()
                .id("forge-body")
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .child(body),
        );
        let view = cx.weak_entity();
        let outside = move |_: &mut Window, cx: &mut App| {
            // An error here means that the view is gone.
            let _ = view.update(cx, |this, cx| {
                if !this.busy {
                    cx.emit(Word::Close);
                }
            });
        };
        div()
            .child(dialog::float(content, window, outside))
            .children(self.desk.draw())
    }
}
