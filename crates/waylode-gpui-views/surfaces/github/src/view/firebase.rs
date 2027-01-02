// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Firebase App Hosting: what is deployed, and deploying a commit. Nothing is
//! asked of Google before the person presses a button; only then does the
//! clock look again while a rollout moves.

use gpui::{
    div, prelude::*, px, ClipboardItem, Context, Div, Entity, EventEmitter, Subscription, Window,
};
use waylode_gpui_views::kit::format::{date_time, now_seconds, short_hash};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::widgets::{button, caption, disclosure, empty, loading, notice, Tone};
use waylode_gpui_views::kit::{Load, TextField, Theme, ToastKind};

use super::desk::{field_text, hear, pick, press, retry, select, Desk, Link, Seat, Word};
use super::parts::{column, labelled, line, panel, section_title, text_box};
use super::watch::{phase_ink, timeline, Strip, Watch, Watches};
use crate::model::actions::verdict_label;
use crate::model::delivery::{
    any_in_flight, commit_problem, current_rollout, rollout_phase, rollout_row,
    rollout_state_label, TimelineRow,
};
use crate::model::firebase::{describe_account, failure_kind_label, Diagnostics};
use crate::model::runs::Question;
use crate::model::text::{first_clause, summarize_walk};
use crate::wire::{
    BackendInfo, FirebaseAccount, FirebaseBackendsReport, FirebaseFailure, FirebaseFailureKind,
    FirebaseRolloutsReport, FirebaseStatus, PolicyVerdict, RolloutCreateOutcome, RolloutInfo,
};

pub struct FirebaseView {
    desk: Desk<Self>,
    active: bool,
    status: Load<FirebaseStatus>,
    alias: String,
    backend: String,
    backends: Load<FirebaseBackendsReport>,
    backends_turn: Turn,
    rollouts: Load<FirebaseRolloutsReport>,
    rollouts_turn: Turn,
    read_at: Option<i64>,
    /// The person read this backend's rollouts, so the clock may do it too.
    allowed: bool,
    watch: Watch,
    backend_field: Entity<TextField>,
    commit: Entity<TextField>,
    deploying: bool,
    deploy_turn: Turn,
    deploy: Option<Result<RolloutCreateOutcome, String>>,
    verdict: Option<(&'static str, PolicyVerdict)>,
    _heard: Vec<Subscription>,
}

impl EventEmitter<Word> for FirebaseView {}

impl Seat for FirebaseView {
    fn desk(&mut self) -> &mut Desk<Self> {
        &mut self.desk
    }
}

impl Watches for FirebaseView {
    fn watch(&mut self) -> &mut Watch {
        &mut self.watch
    }

    fn moving(&self) -> bool {
        self.allowed && any_in_flight(&self.rows())
    }

    fn is_active(&self) -> bool {
        self.active
    }

    fn look(&mut self, cx: &mut Context<Self>) {
        let turn = self.rollouts_turn.next();
        let (project, backend) = (self.project(), self.backend.clone());
        self.read(
            cx,
            move |link| {
                link.backend
                    .firebase_rollouts(&link.repo, &project, &backend)
            },
            move |this, answer, cx| {
                // Another backend was picked, or a person asked meanwhile.
                if !this.rollouts_turn.is_current(turn) {
                    this.looked(false, cx);
                    return;
                }
                let ok = match answer {
                    Ok(done) => {
                        this.verdict = Some(("rollouts", done.policy));
                        let ok = done.output.checked;
                        if ok {
                            this.rollouts = Load::Ready(done.output);
                            this.read_at = Some(now_seconds());
                        }
                        ok
                    }
                    Err(why) => {
                        this.rollouts.finish(Err(why));
                        false
                    }
                };
                this.looked(ok, cx);
            },
        );
    }
}

impl FirebaseView {
    pub fn new(link: Link, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let backend_field = cx.new(|cx| {
            TextField::new("firebase-backend-id", "Backend", cx)
                .placeholder("backend id")
                .monospace()
        });
        let commit = cx.new(|cx| {
            TextField::new("firebase-commit", "Commit", cx)
                .placeholder("full 40-character commit SHA")
                .monospace()
        });
        let heard = vec![
            hear(
                &backend_field,
                window,
                cx,
                |this: &mut Self, text, cx| this.pick_backend(text.trim(), cx),
                |_, _, _| {},
            ),
            hear(
                &commit,
                window,
                cx,
                |this: &mut Self, _, _| this.deploy = None,
                |this, window, cx| this.ask_deploy(window, cx),
            ),
        ];
        let mut view = Self {
            desk: Desk::new(link),
            active: true,
            status: Load::Idle,
            alias: String::new(),
            backend: String::new(),
            backends: Load::Idle,
            backends_turn: Turn::default(),
            rollouts: Load::Idle,
            rollouts_turn: Turn::default(),
            read_at: None,
            allowed: false,
            watch: Watch::default(),
            backend_field,
            commit,
            deploying: false,
            deploy_turn: Turn::default(),
            deploy: None,
            verdict: None,
            _heard: heard,
        };
        view.read_status(cx);
        view
    }

    pub fn set_active(&mut self, active: bool, cx: &mut Context<Self>) {
        self.active = active;
        self.follow(cx);
    }

    fn rows(&self) -> Vec<TimelineRow> {
        let report = self.rollouts.value().filter(|report| report.checked);
        let rollouts = report.into_iter().flat_map(|report| &report.rollouts);
        rollouts.map(rollout_row).collect()
    }

    fn project(&self) -> String {
        let status = self.status.value().into_iter();
        let mut projects = status.flat_map(|status| &status.projects);
        let found = projects.find(|project| project.alias == self.alias);
        found.map_or(String::new(), |project| project.project_id.clone())
    }

    fn read_status(&mut self, cx: &mut Context<Self>) {
        self.status.start();
        self.read(
            cx,
            |link| link.backend.firebase_status(&link.repo),
            |this, answer, cx| {
                this.status.finish(answer);
                let Some(status) = this.status.value() else {
                    return;
                };
                let known = status.projects.iter().any(|p| p.alias == this.alias);
                let only = match status.projects.as_slice() {
                    [only] => only.alias.clone(),
                    _ => String::new(),
                };
                if !known {
                    this.pick_project(&only, cx);
                }
            },
        );
        cx.notify();
    }

    fn pick_project(&mut self, alias: &str, cx: &mut Context<Self>) {
        if self.alias == alias {
            return;
        }
        self.alias = alias.into();
        self.backends_turn.next();
        self.backends = Load::Idle;
        self.verdict = None;
        self.pick_backend("", cx);
    }

    fn pick_backend(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.backend != id {
            self.backend = id.into();
            self.rollouts_turn.next();
            self.rollouts = Load::Idle;
            self.read_at = None;
            self.allowed = false;
            self.deploy_turn.next();
            self.deploy = None;
            self.follow(cx);
            if field_text(&self.backend_field, cx).trim() != id {
                self.backend_field
                    .update(cx, |field, cx| field.set_text(id, cx));
            }
        }
        cx.notify();
    }

    fn read_backends(&mut self, cx: &mut Context<Self>) {
        let (turn, project) = (self.backends_turn.next(), self.project());
        self.backends.start();
        self.read(
            cx,
            move |link| link.backend.firebase_backends(&link.repo, &project),
            move |this, answer, cx| {
                if !this.backends_turn.is_current(turn) {
                    return;
                }
                let answer = answer.map(|done| {
                    this.verdict = Some(("backends", done.policy));
                    done.output
                });
                this.backends.finish(answer);
                let report = this.backends.value().filter(|r| r.checked);
                let only = report.and_then(|report| match report.backends.as_slice() {
                    [only] => Some(only.id.clone()),
                    _ => None,
                });
                if let Some(only) = only.filter(|_| this.backends.error().is_none()) {
                    this.pick_backend(&only, cx);
                }
            },
        );
        cx.notify();
    }

    fn read_rollouts(&mut self, cx: &mut Context<Self>) {
        let turn = self.rollouts_turn.next();
        let (project, backend) = (self.project(), self.backend.clone());
        self.rollouts.start();
        self.read(
            cx,
            move |link| {
                link.backend
                    .firebase_rollouts(&link.repo, &project, &backend)
            },
            move |this, answer, cx| {
                if !this.rollouts_turn.is_current(turn) {
                    return;
                }
                let answer = answer.map(|done| {
                    this.verdict = Some(("rollouts", done.policy));
                    done.output
                });
                this.allowed = answer.as_ref().is_ok_and(|report| report.checked);
                this.rollouts.finish(answer);
                this.read_at = Some(now_seconds());
                this.start_over(cx);
            },
        );
        cx.notify();
    }

    fn ask_deploy(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let commit = field_text(&self.commit, cx).trim().to_lowercase();
        let (project, backend) = (self.project(), self.backend.clone());
        if self.deploying
            || commit_problem(&commit).is_some()
            || project.is_empty()
            || backend.is_empty()
        {
            return;
        }
        let short = short_hash(&commit).to_string();
        let question = Question {
            title: format!("Deploy {short} to {backend}?"),
            message: format!("This starts a build of {short} and moves production traffic on {backend} in {project} to it. App Hosting has no rollback command, so Waylode cannot undo this — reverting means deploying an earlier commit. The commit must exist in the backend's connected GitHub repository, which is not necessarily this checkout."),
            confirm: format!("Deploy {short} to {backend}"),
            destructive: true,
        };
        self.deploy = None;
        self.confirm(question, window, cx, move |this, yes, _, cx| {
            if yes {
                this.start_deploy(project, backend, commit, cx);
            }
        });
    }

    fn start_deploy(
        &mut self,
        project: String,
        backend: String,
        commit: String,
        cx: &mut Context<Self>,
    ) {
        let turn = self.deploy_turn.next();
        self.deploying = true;
        self.read(
            cx,
            move |link| {
                let b = &link.backend;
                b.firebase_create_rollout(&link.repo, &project, &backend, &commit)
            },
            move |this, answer, cx| {
                this.deploying = false;
                let said = match &answer {
                    Ok(done) if done.output.created => None,
                    Ok(done) => Some(done.output.error.clone().unwrap_or_default()),
                    Err(why) => Some(why.clone()),
                };
                if !this.deploy_turn.is_current(turn) {
                    // Another backend is on screen now, so it is said elsewhere.
                    if let Some(why) = said {
                        let text = format!("Rollout was not created: {why}");
                        this.say(ToastKind::Error, text, cx);
                    }
                    return;
                }
                this.deploy = Some(answer.map(|done| {
                    this.verdict = Some(("deploy", done.policy));
                    done.output
                }));
            },
        );
        cx.notify();
    }

    fn diagnostics(&self, generated_at: i64) -> String {
        let project = self.project();
        let deploy = self.deploy.as_ref();
        Diagnostics {
            repo: &self.desk.link.repo,
            generated_at,
            status: self.status.value(),
            status_error: self.status.error(),
            project_alias: &self.alias,
            project_id: &project,
            backend_id: &self.backend,
            backends: self.backends.value(),
            backends_error: self.backends.error(),
            rollouts: self.rollouts.value(),
            rollouts_error: self.rollouts.error(),
            deploy: deploy.and_then(|deploy| deploy.as_ref().ok()),
            deploy_error: deploy.and_then(|deploy| deploy.as_ref().err().map(String::as_str)),
        }
        .text()
    }

    // Drawing.

    fn details(
        &self,
        key: &'static str,
        label: &'static str,
        text: String,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let open = self.desk.is_open(key);
        column()
            .child(disclosure(key, label, open, theme).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.desk.toggle(key);
                    cx.notify();
                },
            )))
            .when(open, |this| {
                this.child(text_box(format!("{key}-text"), label, &text, theme))
            })
    }

    #[allow(clippy::too_many_arguments)]
    fn failed(
        &self,
        key: &'static str,
        lead: &str,
        failure: &FirebaseFailure,
        account: Option<&FirebaseAccount>,
        raw: Option<&String>,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let tone = if failure.kind == FirebaseFailureKind::Unknown {
            Tone::Muted
        } else {
            Tone::Warn
        };
        let needs: Vec<String> = [
            ("Permission", &failure.permission),
            ("Role", &failure.role),
            ("API", &failure.api),
        ]
        .into_iter()
        .filter_map(|(name, value)| value.as_ref().map(|value| format!("{name} {value}")))
        .collect();
        let text = format!(
            "{lead}: {} · {}",
            failure.title,
            failure_kind_label(failure.kind)
        );
        column()
            .child(notice(format!("{key}-failed"), text, tone, theme))
            .child(failure.next_step.clone())
            .when(!needs.is_empty(), |this| {
                this.child(caption(needs.join(" · "), theme))
            })
            .when(account.is_some(), |this| {
                let account = describe_account(account);
                this.child(caption(format!("Firebase CLI account: {account}"), theme))
            })
            .children(
                raw.filter(|raw| !raw.is_empty())
                    .map(|raw| self.details(key, "What the CLI said", raw.clone(), theme, cx)),
            )
    }

    fn partial(
        &self,
        key: &'static str,
        what: &str,
        why: &str,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let lead = first_clause(why).map_or(String::new(), |lead| format!(" — {lead}"));
        let text = format!("{what} is incomplete{lead}");
        column()
            .child(notice(format!("{key}-partial"), text, Tone::Warn, theme))
            .child(self.details(
                key,
                "What the engine reported",
                summarize_walk(why),
                theme,
                cx,
            ))
    }

    fn pickers(&self, status: &FirebaseStatus, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let project = self.project();
        let named = |alias: &str, id: &str| {
            let default = status.default_alias.as_deref() == Some(alias);
            format!("{alias} — {id}{}", if default { " (default)" } else { "" })
        };
        let shown = if project.is_empty() {
            "Select a project…".to_string()
        } else {
            named(&self.alias, &project)
        };
        let projects: Vec<(String, String)> = status
            .projects
            .iter()
            .map(|p| (p.alias.clone(), named(&p.alias, &p.project_id)))
            .collect();
        let projects = select(
            "firebase-project",
            "Project",
            shown,
            None,
            theme,
            cx,
            move |this: &mut Self| {
                let rows = projects.iter().map(|(alias, label)| {
                    let (on, alias) = (*alias == this.alias, alias.clone());
                    pick(label.clone(), Some(on), move |this: &mut Self, _, cx| {
                        this.pick_project(&alias, cx)
                    })
                });
                rows.collect()
            },
        );
        let known: Vec<BackendInfo> = self
            .backends
            .value()
            .filter(|report| report.checked)
            .map_or_else(Vec::new, |report| report.backends.clone());
        let backend = if known.is_empty() {
            div()
                .w(px(170.))
                .child(self.backend_field.clone())
                .into_any_element()
        } else {
            let shown = match self.backend.as_str() {
                "" => "Select a backend…".to_string(),
                id => id.to_string(),
            };
            select(
                "firebase-backend",
                "Backend",
                shown,
                None,
                theme,
                cx,
                move |this: &mut Self| {
                    let rows = known.iter().map(|backend| {
                        let (on, id) = (backend.id == this.backend, backend.id.clone());
                        let label = match backend.location.as_deref() {
                            None | Some("") => id.clone(),
                            Some(place) => format!("{id} — {place}"),
                        };
                        pick(label, Some(on), move |this: &mut Self, _, cx| {
                            this.pick_backend(&id, cx)
                        })
                    });
                    rows.collect()
                },
            )
            .into_any_element()
        };
        let none = project.is_empty().then_some("Select a project first");
        let list_off = none.or(self
            .backends
            .is_loading()
            .then_some("The backends are being listed"));
        let check_off = none
            .or(self.backend.is_empty().then_some("Select a backend first"))
            .or(self
                .rollouts
                .is_loading()
                .then_some("The rollouts are being listed"));
        line()
            .items_end()
            .child(labelled("Project", projects, theme))
            .child(labelled("Backend", backend, theme))
            .child(press(
                "firebase-list",
                "List backends",
                Tone::Neutral,
                list_off,
                theme,
                cx,
                |this: &mut Self, _, cx| this.read_backends(cx),
            ))
            .when(status.rollout_listing.available, |this| {
                this.child(press(
                    "firebase-check",
                    "Check rollouts",
                    Tone::Neutral,
                    check_off,
                    theme,
                    cx,
                    |this: &mut Self, _, cx| this.read_rollouts(cx),
                ))
            })
    }

    fn backends(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let out = column();
        if let Some(why) = self.backends.error() {
            let text = format!("Backend listing unavailable: {why}");
            return out.child(notice("firebase-backends", text, Tone::Warn, theme));
        }
        let Some(report) = self.backends.value() else {
            return out.when(self.backends.is_loading(), |this| {
                this.child(caption("Listing backends…", theme))
            });
        };
        if !report.checked {
            let lead = "Backend listing did not run";
            if let Some(failure) = &report.failure {
                let (account, raw) = (report.account.as_ref(), report.error.as_ref());
                let key = "firebase-backends-raw";
                return out.child(self.failed(key, lead, failure, account, raw, theme, cx));
            }
            let why = report.error.as_deref().unwrap_or("no reason was reported");
            let text = format!("{lead}: {why}");
            return out.child(notice("firebase-backends", text, Tone::Warn, theme));
        }
        let (count, project) = (report.backends.len(), &report.project_id);
        let text = if count > 0 {
            let noun = if count == 1 { "backend" } else { "backends" };
            let more = if report.truncated {
                "; more exist. This is not complete coverage."
            } else {
                "."
            };
            format!("{count} {noun} on {project}{more}")
        } else if report.truncated || report.walk_incomplete.is_some() {
            "No backends in the listing shown.".into()
        } else {
            format!("No App Hosting backends exist on {project}.")
        };
        out.children(
            report.walk_incomplete.as_ref().map(|why| {
                self.partial("firebase-backends-why", "Backend listing", why, theme, cx)
            }),
        )
        .child(caption(text, theme))
    }

    fn rollout(&self, rollout: &RolloutInfo, theme: &Theme) -> Div {
        let ink = phase_ink(rollout_phase(&rollout.state), theme);
        let commit = rollout.commit.as_ref();
        let message = commit.and_then(|commit| commit.message.clone());
        line()
            .child(
                div()
                    .text_color(ink)
                    .child(rollout_state_label(&rollout.state)),
            )
            .children(commit.map(|commit| caption(short_hash(&commit.hash).to_string(), theme)))
            .when(commit.is_some_and(|commit| !commit.present_locally), |this| {
                this.child(
                    div()
                        .id(gpui::SharedString::from(format!("not-local-{}", rollout.id)))
                        .text_color(theme.warn)
                        .tooltip(waylode_gpui_views::kit::widgets::tip("This commit is not in the opened checkout — a force-push, a fork, or a shallow clone."))
                        .child("not local"),
                )
            })
            .child(div().truncate().child(message.unwrap_or(rollout.id.clone())))
            .children(
                rollout
                    .error
                    .clone()
                    .map(|why| div().text_color(theme.danger).child(why)),
            )
    }

    fn rollouts(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let mut out = column();
        let again =
            |this: &mut Self, _: &mut Window, cx: &mut Context<Self>| this.read_rollouts(cx);
        if let Some(why) = self.rollouts.error() {
            let text = format!("Rollout listing unavailable: {why}");
            out = out.child(retry("firebase-rollouts", text, theme, cx, again));
        }
        let Some(report) = self.rollouts.value() else {
            return out.when(self.rollouts.is_loading(), |this| {
                this.child(loading("rollouts-loading", "Listing rollouts…", theme, cx))
            });
        };
        if !report.checked {
            let lead = "Rollout listing did not run";
            let Some(failure) = &report.failure else {
                let why = report.error.as_deref().unwrap_or("no reason was reported");
                let text = format!("{lead}: {why}");
                return out.child(retry("firebase-rollouts", text, theme, cx, again));
            };
            let (account, raw) = (report.account.as_ref(), report.error.as_ref());
            let key = "firebase-rollouts-raw";
            return out
                .child(self.failed(key, lead, failure, account, raw, theme, cx))
                .child(line().child(press(
                    "firebase-rescan",
                    "Rescan",
                    Tone::Neutral,
                    None,
                    theme,
                    cx,
                    again,
                )));
        }
        let bounded = report.truncated || report.walk_incomplete.is_some();
        out = out
            .child(caption(
                format!(
                    "Rollouts for {} in {}",
                    report.backend_id, report.project_id
                ),
                theme,
            ))
            .children(report.walk_incomplete.as_ref().map(|why| {
                self.partial("firebase-rollouts-why", "Rollout listing", why, theme, cx)
            }));
        if let Some(live) = current_rollout(&report.rollouts) {
            let mut text = match &live.commit {
                None => format!("Live: rollout {}, no source commit reported", live.id),
                Some(commit) => {
                    let here = if commit.present_locally {
                        ""
                    } else {
                        " (not in this checkout)"
                    };
                    let message = match &commit.message {
                        Some(message) => format!(" · {message}"),
                        None => String::new(),
                    };
                    format!("Live: {}{here}{message}", short_hash(&commit.hash))
                }
            };
            if bounded {
                text.push_str(" · within the rollouts shown");
            }
            out = out.child(text);
        }
        if report.rollouts.is_empty() {
            let title = if bounded {
                "No rollouts in the listing shown"
            } else {
                "This backend has never deployed"
            };
            return out.child(empty("rollouts-empty", title, "", theme));
        }
        let rows = self.rows();
        let strip = Strip {
            title: "Deploy duration and outcome",
            rows: &rows,
            now: if self.watch.live == super::watch::Live::On {
                now_seconds()
            } else {
                self.read_at.unwrap_or_default()
            },
            checked: true,
            truncated: bounded,
            error: report.error.as_deref(),
            noun: "rollouts",
            live: &self.watch.live,
            expanded: self.desk.is_open("rollouts-strip"),
        };
        let count = report.rollouts.len();
        out.child(timeline("rollouts-strip", strip, theme, cx, again))
            .child(
                column()
                    .id("rollout-rows")
                    .max_h(px(260.))
                    .overflow_y_scroll()
                    .children(report.rollouts.iter().map(|r| self.rollout(r, theme))),
            )
            .when(report.truncated, |this| {
                this.child(div().text_color(theme.warn).child(format!(
                    "Showing {count} rollouts; more exist. This is not complete coverage."
                )))
            })
            .children(
                self.read_at
                    .map(|at| caption(format!("Checked {}", date_time(at)), theme)),
            )
    }

    fn deploy_card(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let commit = field_text(&self.commit, cx).trim().to_string();
        let problem = commit_problem(&commit);
        let off = if self.deploying {
            Some("The rollout is being created")
        } else {
            problem.as_deref()
        };
        let label = if self.deploying {
            "Deploying…"
        } else {
            "Review deploy…"
        };
        let mut out = panel(theme).child(section_title("Deploy a commit")).child(
            line()
                .child(div().flex_1().min_w(px(200.)).child(self.commit.clone()))
                .child(press(
                    "firebase-deploy",
                    label,
                    Tone::Danger,
                    off,
                    theme,
                    cx,
                    |this: &mut Self, window, cx| this.ask_deploy(window, cx),
                )),
        );
        if let Some(why) = problem.filter(|_| !commit.is_empty()) {
            out = out.child(div().text_color(theme.warn).child(why));
        }
        let done = match &self.deploy {
            None => return out,
            Some(Err(why)) => {
                let text = format!("Rollout was not created: {why}");
                return out.child(notice("firebase-deployed", text, Tone::Danger, theme));
            }
            Some(Ok(done)) => done,
        };
        if done.created {
            let more = match &done.unconfirmed {
                Some(why) => format!(" {why}"),
                None => String::new(),
            };
            let text = format!(
                "Rollout started for {} on {}.{more}",
                short_hash(&done.git_commit),
                done.backend_id
            );
            return out.child(notice("firebase-deployed", text, Tone::Ok, theme));
        }
        let lead = if done.unconfirmed.is_some() {
            "Rollout outcome unknown"
        } else {
            "Rollout was not created"
        };
        if let Some(failure) = &done.failure {
            let (account, raw) = (done.account.as_ref(), done.error.as_ref());
            let key = "firebase-deploy-raw";
            return out.child(self.failed(key, lead, failure, account, raw, theme, cx));
        }
        let (why, tone) = match &done.unconfirmed {
            Some(why) => (why.as_str(), Tone::Warn),
            None => {
                let why = done.error.as_deref();
                (
                    why.unwrap_or("the Firebase CLI gave no reason"),
                    Tone::Danger,
                )
            }
        };
        out.child(notice(
            "firebase-deployed",
            format!("{lead}: {why}"),
            tone,
            theme,
        ))
    }

    fn body(&self, status: &FirebaseStatus, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let mut out = column();
        if !status.configured {
            return out.child(empty(
                "firebase-none",
                "No Firebase config in this repository",
                "A .firebaserc or firebase.json at the repository root enables this panel.",
                theme,
            ));
        }
        for (id, name, why) in [
            ("firebase-rc", ".firebaserc", &status.firebaserc_error),
            ("firebase-json", "firebase.json", &status.firebasejson_error),
        ] {
            if let Some(why) = why {
                let text = format!("{name} couldn't be read: {why}");
                out = out.child(notice(id, text, Tone::Warn, theme));
            }
        }
        let cli = &status.cli;
        if !cli.present {
            let reason = cli.reason.as_ref();
            return match &cli.failure {
                Some(failure) => out.child(self.failed(
                    "firebase-cli",
                    "Firebase CLI unavailable",
                    failure,
                    None,
                    reason,
                    theme,
                    cx,
                )),
                None => {
                    let why = reason.cloned();
                    let why = why.unwrap_or_else(|| "The Firebase CLI is not available.".into());
                    out.child(notice("firebase-cli", why, Tone::Warn, theme))
                }
            };
        }
        if status.projects.is_empty() {
            return out.child(notice(
                "firebase-projects",
                "No project alias is configured in .firebaserc, so there is nothing to query.",
                Tone::Warn,
                theme,
            ));
        }
        let project = match self.project().as_str() {
            "" => "the project".to_string(),
            project => project.to_string(),
        };
        let listing = &status.rollout_listing;
        out.when(status.projects_truncated, |this| {
            this.child(notice("firebase-more", ".firebaserc names more project aliases than are listed here. This is not complete coverage of the file.", Tone::Warn, theme))
        })
        .when(!status.has_apphosting_config && status.firebasejson_error.is_none(), |this| {
            this.child(caption("firebase.json carries no apphosting key, so this checkout is not configured to deploy to App Hosting. Backends that already exist on the project are still listed below.", theme))
        })
        .child(self.pickers(status, theme, cx))
        .child(caption(format!("Listing backends or rollouts runs the Firebase CLI as your signed-in Google account. If the App Hosting API is not enabled on {project}, the CLI enables it — a change to your Google Cloud project."), theme))
        .when(!listing.available, |this| {
            let why = listing.reason.clone();
            let why = why.unwrap_or_else(|| {
                "This Firebase CLI does not expose rollout listing.".into()
            });
            this.child(notice("firebase-listing", why, Tone::Warn, theme))
        })
        .child(self.backends(theme, cx))
        .child(self.rollouts(theme, cx))
        .when(!self.project().is_empty() && !self.backend.is_empty(), |this| {
            this.child(self.deploy_card(theme, cx))
        })
        .children(self.verdict.as_ref().map(|(what, policy)| {
            caption(format!("Policy on {what}: {}", verdict_label(policy)), theme)
        }))
    }
}

impl Render for FirebaseView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let theme = &theme;
        let mut out = column()
            .id("firebase")
            .debug_selector(|| "firebase".into())
            .gap(px(8.))
            .child(section_title("Firebase App Hosting"));
        if let Some(why) = self.status.error() {
            let text = format!("Firebase status couldn't be read: {why}");
            out = out.child(retry(
                "firebase-status",
                text,
                theme,
                cx,
                |this: &mut Self, _, cx| this.read_status(cx),
            ));
        }
        if let Some(status) = self.status.value().cloned() {
            out = out.child(self.body(&status, theme, cx));
        } else if self.status.is_loading() {
            out = out.child(loading("firebase-loading", "Reading Firebase…", theme, cx));
            return out.children(self.desk.draw());
        }
        out.child(line().child(
            button("firebase-copy", "Copy diagnostics", Tone::Neutral, theme).on_click(
                cx.listener(|this, _, _, cx| {
                    let text = this.diagnostics(now_seconds());
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                    this.say(ToastKind::Success, "Copied", cx);
                }),
            ),
        ))
        .child(self.details(
            "firebase-diagnostics",
            "Diagnostics",
            self.diagnostics(self.read_at.unwrap_or_default()),
            theme,
            cx,
        ))
        .children(self.desk.draw())
    }
}
