// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Writing and making a commit.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use gpui::{
    actions, div, prelude::*, px, AnyElement, App, ClickEvent, Context, Entity, EventEmitter,
    FocusHandle, Focusable, FontWeight, Role, SharedString, Subscription, Task, Window,
};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, checkbox, chip, disclosure, dot, icon_button, notice, row_id, segment,
    segments, tip, Tone,
};
use waylode_gpui_views::kit::{
    bind, icon, DialogAnswer, DialogSpec, Icon, MenuEntry, TextField, TextFieldEvent, Theme,
    ToastKind,
};

use super::agent_panel::blocked as agent_blocked;
use super::hands::Hands;
use super::parts::{disabled_button, remark, HookNotice, OpenMenu};
use super::repo::{Switched, ALREADY_RUNNING, NO_REPOSITORY};
use crate::backend::Backend;
use crate::model::agent::CLEAN;
use crate::model::commit::{
    append_trailer, has_trailer, identity_problem, is_only_co_authors, is_unedited_template,
    parse_co_author, resolve_session, template_draft, verdict_detail, verdict_label, Attribution,
    CoAuthor, Resolved, Session, QUICK_CONFLICTS, QUICK_EMPTY,
};
use crate::model::files::split_path;
use crate::model::preview::{self, FANOUT};
use crate::model::text::{failure, failure_line};
use crate::wire::{
    AiGeneration, CommitRequest, IdentityScope, Outcome, PolicyStatus, PolicyVerdict,
    PreviewFileResult, Refusal, ShownFindings,
};

actions!(waylode_commit_composer, [CommitAll]);

const COMPOSER: &str = "CommitMessage";

pub(super) fn bind_keys(cx: &mut App) {
    bind(
        cx,
        // The field inside has no key of its own for this.
        COMPOSER,
        vec![("shift-secondary-enter", Box::new(CommitAll))],
    );
}

/// The commit that a fixup or squash commit is for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommitTarget {
    /// A `squash!` commit, else a `fixup!` one.
    pub squash: bool,
    pub commit_id: String,
    pub summary: String,
}

impl CommitTarget {
    fn word(&self) -> &'static str {
        if self.squash {
            "squash"
        } else {
            "fixup"
        }
    }

    fn short(&self) -> &str {
        self.commit_id.get(..8).unwrap_or(&self.commit_id)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Signing {
    Git,
    Sign,
    Unsigned,
}

impl Signing {
    fn label(self) -> &'static str {
        match self {
            Self::Git => "Signing: Git default",
            Self::Sign => "Sign this commit",
            Self::Unsigned => "Don't sign this commit",
        }
    }
}

/// The form that asks who is committing.
struct Identity {
    name: Entity<TextField>,
    email: Entity<TextField>,
    scope: IdentityScope,
    saving: bool,
    error: Option<String>,
    _watch: Vec<Subscription>,
}

enum Problem {
    Secrets {
        message: String,
        shown: ShownFindings,
        quick: bool,
    },
    Identity(Identity),
    Other(String),
}

/// What a commit would break, for one set of staged files.
#[derive(Default)]
struct Preview {
    key: (String, Vec<String>),
    token: Option<String>,
    summary: Option<preview::Summary>,
    failed: bool,
    details: bool,
    task: Option<Task<()>>,
}

/// The person wants an agent to commit instead.
pub struct AskAgent;

pub struct Composer {
    hands: Hands,
    message: Entity<TextField>,
    /// What was written for the other repositories.
    drafts: HashMap<String, String>,
    path: Option<String>,
    template: Option<String>,
    amending: bool,
    target: Option<CommitTarget>,
    include_unstaged: bool,
    skip_hooks: bool,
    sign_off: bool,
    signing: Signing,
    sessions: Vec<Session>,
    attribution: Attribution,
    signing_menu: OpenMenu<Signing>,
    session_menu: OpenMenu<Attribution>,
    authors: Vec<CoAuthor>,
    authors_open: bool,
    author: Entity<TextField>,
    author_error: Option<String>,
    generating: Option<Task<()>>,
    generation: Option<AiGeneration>,
    generation_error: Option<String>,
    hook: Option<Entity<HookNotice>>,
    problem: Option<Problem>,
    verdict: Option<PolicyVerdict>,
    preview: Preview,
    _watch: Vec<Subscription>,
}

impl EventEmitter<AskAgent> for Composer {}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.message.focus_handle(cx)
    }
}

const PLACEHOLDER: &str = "Commit message (e.g. feat: add auth)…";

impl Composer {
    pub fn new(hands: Hands, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let message = cx.new(|cx| {
            TextField::new("commit-message", "Commit message", cx)
                .placeholder(PLACEHOLDER)
                .multiline(3, 10)
        });
        let author = cx.new(|cx| {
            TextField::new("co-author", "Custom co-author", cx).placeholder("Name <email@domain>")
        });
        let watch = vec![
            cx.subscribe_in(&message, window, |this, _, event, window, cx| match event {
                TextFieldEvent::Changed => cx.notify(),
                TextFieldEvent::Submitted => this.commit(false, None, window, cx),
                TextFieldEvent::Blurred => {}
            }),
            cx.subscribe(&author, |this, _, event: &TextFieldEvent, cx| match event {
                TextFieldEvent::Changed => {
                    this.author_error = None;
                    cx.notify();
                }
                TextFieldEvent::Submitted => this.add_author(cx),
                TextFieldEvent::Blurred => {}
            }),
            cx.observe(&hands.repo, |this, _, cx| {
                this.refresh_preview(cx);
                cx.notify();
            }),
            cx.subscribe(&hands.repo, |this, _, _: &Switched, cx| this.switched(cx)),
        ];
        let mut this = Self {
            hands,
            message,
            drafts: HashMap::new(),
            path: None,
            template: None,
            amending: false,
            target: None,
            include_unstaged: false,
            skip_hooks: false,
            sign_off: false,
            signing: Signing::Git,
            sessions: Vec::new(),
            attribution: Attribution::Auto,
            signing_menu: OpenMenu::default(),
            session_menu: OpenMenu::default(),
            authors: Vec::new(),
            authors_open: false,
            author,
            author_error: None,
            generating: None,
            generation: None,
            generation_error: None,
            hook: None,
            problem: None,
            verdict: None,
            preview: Preview::default(),
            _watch: watch,
        };
        this.switched(cx);
        this
    }

    /// Keeps what was written for the repository before and starts over.
    fn switched(&mut self, cx: &mut Context<Self>) {
        let path = self.hands.repo.read(cx).path().map(str::to_string);
        let text = self.message.read(cx).text();
        if let Some(old) = self.path.take() {
            self.drafts.insert(old, text);
        }
        let draft = path
            .as_ref()
            .and_then(|path| self.drafts.remove(path))
            .unwrap_or_default();
        self.message
            .update(cx, |message, cx| message.set_text(&draft, cx));
        self.path = path;
        self.template = None;
        self.amending = false;
        self.target = None;
        self.include_unstaged = false;
        self.skip_hooks = false;
        self.sign_off = false;
        self.signing = Signing::Git;
        self.attribution = Attribution::Auto;
        self.signing_menu.close();
        self.session_menu.close();
        self.authors = Vec::new();
        self.authors_open = false;
        self.generating = None;
        self.generation = None;
        self.generation_error = None;
        self.hook = None;
        self.problem = None;
        self.verdict = None;
        self.refresh_placeholder(cx);
        self.refresh_preview(cx);
        self.load_template(cx);
        cx.notify();
    }

    fn load_template(&mut self, cx: &mut Context<Self>) {
        let Some(path) = self.path.clone() else {
            return;
        };
        let read = self
            .hands
            .repo
            .update(cx, |repo, cx| repo.ask(|b, r| b.commit_template(r), cx));
        cx.spawn(async move |this, cx| {
            let answer = read.await;
            // An error here means that the view is gone.
            let _ = this.update(cx, |this, cx| {
                if this.path.as_ref() != Some(&path) {
                    return;
                }
                match answer {
                    Ok(template) => {
                        this.template = template;
                        this.apply_template(cx);
                    }
                    Err(why) => {
                        let text = failure("read", "the commit template", &why);
                        this.hands.say(ToastKind::Warning, text, cx);
                    }
                }
            });
        })
        .detach();
    }

    fn apply_template(&mut self, cx: &mut Context<Self>) {
        let new = !self.amending && self.target.is_none();
        let draft = self.message.read(cx).text();
        if let Some(text) = template_draft(self.template.as_deref(), &draft, new) {
            self.message
                .update(cx, |message, cx| message.set_text(&text, cx));
        }
        cx.notify();
    }

    fn refresh_placeholder(&mut self, cx: &mut Context<Self>) {
        let text = match &self.target {
            Some(target) if target.squash => {
                "Optional additional message (leave empty for --no-edit)…"
            }
            Some(_) => "Optional note (leave empty for automatic fixup! message)…",
            None if self.amending => "Keep existing message (--no-edit), or type a new message…",
            None => PLACEHOLDER,
        };
        self.message
            .update(cx, |message, cx| message.set_placeholder(text, cx));
    }

    pub fn set_amending(&mut self, amending: bool, cx: &mut Context<Self>) {
        self.amending = amending;
        if amending {
            self.target = None;
        }
        self.refresh_placeholder(cx);
        self.apply_template(cx);
    }

    /// Makes the next commit a fixup or squash of an older one.
    pub fn set_target(&mut self, target: Option<CommitTarget>, cx: &mut Context<Self>) {
        if target.is_some() {
            self.amending = false;
        }
        self.target = target;
        self.refresh_placeholder(cx);
        self.apply_template(cx);
    }

    /// The agent sessions of this window.
    pub fn set_sessions(&mut self, sessions: Vec<Session>, cx: &mut Context<Self>) {
        self.sessions = sessions;
        cx.notify();
    }

    /// The people who committed here lately.
    pub fn set_authors(&mut self, authors: Vec<CoAuthor>, cx: &mut Context<Self>) {
        self.authors = authors;
        cx.notify();
    }

    fn resolved(&self) -> Resolved {
        let path = self.path.as_deref().unwrap_or_default();
        resolve_session(&self.attribution, &self.sessions, path)
    }

    fn draft(&self, cx: &App) -> String {
        self.message.read(cx).text()
    }

    fn is_quick(&self) -> bool {
        self.include_unstaged && !self.amending && self.target.is_none()
    }

    fn is_committing(&self, cx: &App) -> bool {
        self.hook.is_some() || self.hands.repo.read(cx).is_running("commit")
    }

    /// Why this cannot be committed now.
    fn blocked(&self, quick: bool, cx: &App) -> Option<&'static str> {
        let repo = self.hands.repo.read(cx);
        let draft = self.draft(cx);
        let files = repo.status_list();
        let staged = files.iter().any(|file| file.is_staged);
        let nothing = if quick {
            files.is_empty()
        } else {
            !staged && !self.amending
        };
        if repo.path().is_none() {
            Some(NO_REPOSITORY)
        } else if self.is_committing(cx) {
            Some("Committing…")
        } else if nothing {
            Some(CLEAN)
        } else if self.amending && is_only_co_authors(&draft) {
            Some("Add a commit subject above the Co-authored-by: trailer, or clear the message to keep the existing one")
        } else if is_unedited_template(self.template.as_deref(), &draft) {
            Some("Edit the commit template before you commit")
        } else if repo.conflicted() > 0 {
            Some(QUICK_CONFLICTS)
        } else if draft.trim().is_empty() && !self.amending && self.target.is_none() {
            Some("Enter a commit message")
        } else {
            None
        }
    }

    fn commit_all(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let quick = !self.amending && self.target.is_none();
        if quick && self.blocked(true, cx).is_none() {
            self.include_unstaged = true;
        }
        self.commit(quick, None, window, cx);
    }

    fn commit(
        &mut self,
        force_quick: bool,
        shown: Option<ShownFindings>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let plain = !self.amending && self.target.is_none();
        let quick = (force_quick || self.include_unstaged) && plain;
        if self.blocked(quick, cx).is_some() {
            return;
        }
        let Some(path) = self.path.clone() else {
            return;
        };
        let target = |squash| {
            self.target
                .as_ref()
                .filter(|target| target.squash == squash)
                .map(|target| target.commit_id.clone())
        };
        let request = CommitRequest {
            message: self.draft(cx).trim().to_string(),
            amend: self.amending,
            shown_findings: shown,
            no_verify: Some(self.skip_hooks),
            session_context: self.resolved().context(),
            fixup_target: target(false),
            squash_target: target(true),
            signoff: Some(self.sign_off),
            sign: match self.signing {
                Signing::Git => None,
                Signing::Sign => Some(true),
                Signing::Unsigned => Some(false),
            },
        };
        let hands = self.hands.clone();
        self.hook = Some(cx.new(|cx| HookNotice::new(hands, cx)));
        self.problem = None;
        cx.notify();
        let view = cx.entity();
        self.hands.run(window, cx, async move |hands, cx| {
            let change = move |b: &dyn Backend, r: &str| {
                if quick {
                    b.quick_commit(r, &request)
                } else {
                    b.commit(r, &request)
                }
            };
            let answer = hands.act(&path, "commit", change, cx).await;
            // An error here means that the window closed.
            let _ = view.update_in(cx, |this, window, cx| {
                if this.path.as_deref() == Some(&path) {
                    this.hook = None;
                    this.finish(answer, quick, window, cx);
                }
            });
        });
    }

    fn finish(
        &mut self,
        answer: Result<Outcome<String>, String>,
        quick: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.verdict = None;
        match answer {
            Ok(Outcome::Done(done)) => {
                self.verdict = Some(done.policy);
                let next = self.template.clone().unwrap_or_default();
                self.message
                    .update(cx, |message, cx| message.set_text(&next, cx));
                self.amending = false;
                self.target = None;
                self.skip_hooks = false;
                self.signing = Signing::Git;
                self.authors_open = false;
                self.generation = None;
                self.refresh_placeholder(cx);
            }
            Ok(Outcome::Refused(Refusal::SecretScan { message, shown })) => {
                self.problem = Some(Problem::Secrets {
                    message,
                    shown,
                    quick,
                });
            }
            Ok(Outcome::Refused(Refusal::IdentityMissing(_))) => self.ask_identity(window, cx),
            Ok(Outcome::Refused(refusal)) => {
                self.problem = Some(Problem::Other(refusal.message().to_string()));
            }
            Err(why) if why == ALREADY_RUNNING => {}
            Err(why) => self.problem = Some(Problem::Other(why)),
        }
        cx.notify();
    }

    fn ask_identity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let name =
            cx.new(|cx| TextField::new("identity-name", "Name", cx).placeholder("Your name"));
        let email = cx
            .new(|cx| TextField::new("identity-email", "Email", cx).placeholder("you@example.org"));
        let watch =
            [&name, &email]
                .map(|field| {
                    cx.subscribe_in(field, window, |this: &mut Self, _, event, window, cx| {
                        match event {
                            TextFieldEvent::Submitted => this.save_identity(window, cx),
                            _ => cx.notify(),
                        }
                    })
                })
                .into();
        window.focus(&name.focus_handle(cx), cx);
        let known = self
            .hands
            .repo
            .update(cx, |repo, cx| repo.ask(|b, r| b.git_identity(r), cx));
        let fields = (name.clone(), email.clone());
        cx.spawn_in(window, async move |_, cx| {
            // Without an answer the form stays as empty as it is.
            let Ok(known) = known.await else { return };
            let had_name = known.name.is_some();
            for (field, text) in [(&fields.0, known.name), (&fields.1, known.email)] {
                field.update(cx, |field, cx| {
                    if let Some(text) = text.filter(|_| field.is_empty()) {
                        field.set_text(&text, cx);
                    }
                });
            }
            // An error here means that the window closed.
            let _ = fields.1.update_in(cx, |email, window, cx| {
                let at_name = fields.0.focus_handle(cx).is_focused(window);
                if had_name && email.is_empty() && at_name {
                    window.focus(&email.focus_handle(cx), cx);
                }
            });
        })
        .detach();
        self.problem = Some(Problem::Identity(Identity {
            name,
            email,
            scope: IdentityScope::Global,
            saving: false,
            error: None,
            _watch: watch,
        }));
    }

    fn save_identity(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(Problem::Identity(form)) = &mut self.problem else {
            return;
        };
        let (name, email) = (form.name.read(cx).text(), form.email.read(cx).text());
        if form.saving || identity_problem(&name, &email).is_some() {
            return;
        }
        form.saving = true;
        form.error = None;
        let (scope, field) = (form.scope, form.name.clone());
        let path = self.path.clone().unwrap_or_default();
        cx.notify();
        let view = cx.entity();
        self.hands.run(window, cx, async move |hands, cx| {
            let change = move |b: &dyn Backend, r: &str| {
                b.set_git_identity(r, name.trim(), email.trim(), scope)
            };
            let answer = hands.act(&path, "identity", change, cx).await;
            // An error here means that the window closed.
            let _ = view.update_in(cx, |this, window, cx| {
                let Some(Problem::Identity(form)) = &mut this.problem else {
                    return;
                };
                if form.name != field {
                    return;
                }
                match answer {
                    Ok(_) => {
                        this.problem = None;
                        window.focus(&this.focus_handle(cx), cx);
                        this.commit(false, None, window, cx);
                    }
                    Err(why) => {
                        form.saving = false;
                        form.error = Some(why);
                    }
                }
                cx.notify();
            });
        });
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.problem = None;
        window.focus(&self.focus_handle(cx), cx);
        cx.notify();
    }

    fn generate(&mut self, cx: &mut Context<Self>) {
        if self.generating.is_some() {
            return;
        }
        self.generation = None;
        self.generation_error = None;
        let before = self.draft(cx);
        let ask = self.hands.repo.update(cx, |repo, cx| {
            repo.ask(|b, r| b.generate_commit_message(r, None, None), cx)
        });
        self.generating = Some(cx.spawn(async move |this, cx| {
            let answer = ask.await;
            // An error here means that the view is gone.
            let _ = this.update(cx, |this, cx| {
                this.generating = None;
                match answer {
                    Ok(answer) if this.draft(cx) != before => {
                        // The person wrote on meanwhile: their words stay.
                        this.generation_error = Some(format!(
                            "You kept writing, so the generated message was not put in: {}",
                            answer.text
                        ));
                    }
                    Ok(answer) => {
                        this.message
                            .update(cx, |message, cx| message.set_text(&answer.text, cx));
                        this.generation = Some(answer);
                    }
                    Err(why) => {
                        this.generation_error = Some(failure("write", "a commit message", &why));
                    }
                }
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn insert_trailer(&mut self, author: &CoAuthor, cx: &mut Context<Self>) {
        let text = append_trailer(&self.draft(cx), &author.trailer());
        self.message
            .update(cx, |message, cx| message.set_text(&text, cx));
        self.author_error = None;
        cx.notify();
    }

    fn add_author(&mut self, cx: &mut Context<Self>) {
        match parse_co_author(&self.author.read(cx).text()) {
            Ok(author) => {
                self.insert_trailer(&author, cx);
                self.author.update(cx, |field, cx| field.set_text("", cx));
            }
            Err(why) => self.author_error = Some(why),
        }
        cx.notify();
    }

    /// Asks for a message, then stages everything and commits it.
    pub fn quick_commit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let hands = self.hands.clone();
        let repo = hands.repo.read(cx);
        let refused = if repo.path().is_none() {
            Some(NO_REPOSITORY)
        } else if repo.conflicted() > 0 {
            Some(QUICK_CONFLICTS)
        } else if repo.status_list().is_empty() {
            Some(QUICK_EMPTY)
        } else {
            None
        };
        if let Some(why) = refused {
            return hands.say(ToastKind::Error, why, cx);
        }
        let branch = repo.current().map(|branch| branch.name.clone());
        let count = repo.status_list().len();
        let files = if count == 1 {
            "1 file".to_string()
        } else {
            format!("{count} files")
        };
        let draft = self.draft(cx);
        let draft = if is_unedited_template(self.template.as_deref(), &draft) {
            String::new()
        } else {
            draft
        };
        let question = DialogSpec::text("Quick Commit", "Commit message", draft, "Commit all")
            .message(format!(
                "Stage all changes and commit {files} on {}.",
                branch.as_deref().unwrap_or("HEAD")
            ))
            .validate(|text| {
                text.trim()
                    .is_empty()
                    .then(|| "Commit message must not be empty.".to_string())
            });
        let path = self.path.clone().unwrap_or_default();
        let view = cx.entity();
        hands.run(window, cx, async move |hands, cx| {
            let DialogAnswer::Confirmed(Some(text)) = hands.ask(question, cx).await else {
                return;
            };
            let now = hands.repo.read_with(cx, |repo, _| {
                let same = repo.path() == Some(&path)
                    && repo.current().map(|branch| &branch.name) == branch.as_ref();
                (same, repo.conflicted() > 0)
            });
            let problem = match now {
                (false, _) => Some(
                    "Repository changed while the commit dialog was open. Run Quick Commit again.",
                ),
                (_, true) => Some(QUICK_CONFLICTS),
                _ => None,
            };
            if let Some(why) = problem {
                return hands.say(ToastKind::Error, why, cx);
            }
            // An error here means that the window closed.
            let _ = view.update_in(cx, |this, window, cx| {
                this.amending = false;
                this.target = None;
                this.message
                    .update(cx, |message, cx| message.set_text(&text, cx));
                this.commit(true, None, window, cx);
            });
        });
    }

    /// Asks what the staged files would break, once for each set of them.
    fn refresh_preview(&mut self, cx: &mut Context<Self>) {
        let repo = self.hands.repo.read(cx);
        let mut paths: Vec<String> = repo
            .status_list()
            .iter()
            .filter(|file| file.is_staged)
            .map(|file| file.path.clone())
            .collect();
        paths.sort();
        let key = (repo.path().unwrap_or_default().to_string(), paths);
        let settled = self.preview.task.is_some() || !self.preview.failed;
        if self.preview.key == key && settled {
            return;
        }
        if let Some(token) = self.preview.token.take() {
            let cancel = self.hands.repo.update(cx, |repo, cx| {
                repo.ask(move |b, _| b.cancel_preview(&token), cx)
            });
            // Nobody waits for it: a query that goes on only costs time.
            cancel.detach();
        }
        let details = self.preview.details;
        self.preview = Preview {
            key: key.clone(),
            details,
            ..Default::default()
        };
        let mut asked = key.1;
        if key.0.is_empty() || asked.is_empty() {
            return;
        }
        static TOKENS: AtomicU64 = AtomicU64::new(0);
        let token = format!(
            "branches-preview-{}",
            TOKENS.fetch_add(1, Ordering::Relaxed)
        );
        self.preview.token = Some(token.clone());
        let skipped = asked.split_off(asked.len().min(FANOUT));
        let work = self.hands.repo.update(cx, |repo, cx| {
            repo.ask(
                move |b, r| {
                    let (mut files, mut unread) = (Vec::new(), Vec::new());
                    for path in asked {
                        match b.file_content(r, &path) {
                            Ok(text) => files.push((path, text)),
                            Err(why) => unread.push(PreviewFileResult {
                                file_path: path,
                                reason: Some(why),
                                ..Default::default()
                            }),
                        }
                    }
                    let mut outcome = if files.is_empty() {
                        Default::default()
                    } else {
                        b.preview_edits(r, &files, Some(&token))?
                    };
                    outcome.files.extend(unread);
                    Ok(outcome)
                },
                cx,
            )
        });
        self.preview.task = Some(cx.spawn(async move |this, cx| {
            let answer = work.await;
            // An error here means that the view is gone.
            let _ = this.update(cx, |this, cx| {
                this.preview.task = None;
                this.preview.token = None;
                this.preview.failed = answer.is_err();
                this.preview.summary = Some(match answer {
                    Ok(outcome) => preview::Summary::new(&outcome, &skipped),
                    Err(why) => preview::Summary::failed(&why),
                });
                cx.notify();
            });
        }));
    }

    fn head(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let staged = self
            .hands
            .repo
            .read(cx)
            .status_list()
            .iter()
            .any(|file| file.is_staged);
        let generate = if self.generating.is_some() {
            disabled_button("commit-generate", "Writing…", "It is being written.", theme)
        } else if !staged {
            let why = "Stage a change to describe";
            disabled_button("commit-generate", "Generate", why, theme)
        } else {
            button("commit-generate", "Generate", Tone::Neutral, theme)
                .tooltip(tip("Write a message from the staged diff"))
                .on_click(cx.listener(|this, _, _, cx| this.generate(cx)))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .child(
                div()
                    .flex_1()
                    .font_weight(FontWeight::MEDIUM)
                    .child("Commit"),
            )
            .child(
                button("commit-authors", "Co-authors", Tone::Neutral, theme)
                    .aria_expanded(self.authors_open)
                    .tooltip(tip(
                        "Insert Co-authored-by: trailers from recent authors or a custom Name <email>",
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.authors_open = !this.authors_open;
                        cx.notify();
                    })),
            )
            .child(generate)
    }

    fn preview_card(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        if self.preview.key.1.is_empty() {
            return None;
        }
        let summary = self.preview.summary.as_ref();
        let rows = summary.into_iter().flat_map(|summary| {
            summary.files.iter().enumerate().map(|(at, file)| {
                let ink = file.mark().tone().ink(theme);
                let id = row_id("preview-file", at);
                let selector = id.to_string();
                div()
                    .id(id)
                    .debug_selector(move || selector)
                    .aria_label(format!("{}: {}", file.path, file.glance()))
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(TEXT_META)
                    .tooltip(tip(file.title()))
                    .child(dot(ink))
                    .child(
                        div()
                            .flex_none()
                            .max_w(gpui::relative(0.5))
                            .truncate()
                            .child(split_path(&file.path).1),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_right()
                            .text_color(ink)
                            .child(file.glance()),
                    )
            })
        });
        let details = summary.filter(|_| self.preview.details).map(|summary| {
            div().children(summary.files.iter().map(|file| {
                let yes = |on| if on { "yes" } else { "no" };
                let mut lines = vec![
                    file.path.clone(),
                    format!(
                        "parse={} · against={} · indexed={} · delta={}",
                        file.parse_status,
                        file.compared_against,
                        yes(file.indexed),
                        yes(file.delta)
                    ),
                    format!(
                        "bodies not compared={} · ambiguous callers={} · broken={}/{}{}",
                        file.bodies_not_compared,
                        file.ambiguous_callers,
                        file.broken_shown,
                        file.broken_total,
                        if file.broken_truncated {
                            " (truncated)"
                        } else {
                            ""
                        }
                    ),
                ];
                lines.extend(file.degraded.as_ref().map(|why| format!("degraded: {why}")));
                lines.extend(
                    file.walk_incomplete
                        .as_ref()
                        .map(|walk| format!("walk incomplete: {walk}")),
                );
                if !file.available {
                    let why = file.reason.as_deref().unwrap_or("unknown");
                    lines.push(format!("unavailable: {why}"));
                } else if file.unreliable {
                    lines.push("unreliable preview — not \"nothing breaks\"".into());
                }
                div()
                    .py(px(3.))
                    .text_size(TEXT_MICRO)
                    .text_color(theme.muted)
                    .font_family(CODE_FONT)
                    .children(lines.into_iter().map(|line| div().child(line)))
            }))
        });
        Some(
            div()
                .id("commit-preview")
                .debug_selector(|| "commit-preview".into())
                .flex()
                .flex_none()
                .flex_col()
                .gap(px(3.))
                .p(px(6.))
                .rounded(px(8.))
                .border_1()
                .border_color(theme.border)
                .child(
                    div()
                        .flex()
                        .justify_between()
                        .child(caption("What this commit breaks", theme))
                        .children(
                            self.preview
                                .task
                                .is_some()
                                .then(|| caption("Checking…", theme)),
                        ),
                )
                .children(summary.map(|summary| {
                    let ink = if summary.warns {
                        theme.warn
                    } else {
                        theme.muted
                    };
                    div()
                        .text_size(TEXT_META)
                        .text_color(ink)
                        .child(summary.headline.clone())
                }))
                .children(
                    summary
                        .and_then(|summary| summary.reason.clone())
                        .map(|why| caption(why, theme)),
                )
                .children(rows)
                .children(
                    summary
                        .filter(|summary| !summary.files.is_empty())
                        .map(|_| {
                            disclosure(
                                "preview-details",
                                "Preview details",
                                self.preview.details,
                                theme,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.preview.details = !this.preview.details;
                                cx.notify();
                            }))
                        }),
                )
                .children(details)
                .into_any_element(),
        )
    }

    fn authors(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let draft = self.draft(cx);
        let recent = self.authors.iter().enumerate().map(|(at, author)| {
            let id = row_id("co-author", at);
            let label = format!("{} {}", author.name, author.email);
            if has_trailer(&draft, &author.trailer()) {
                return disabled_button(id, label, "Already in the message.", theme);
            }
            let author = author.clone();
            button(id, label, Tone::Neutral, theme)
                .on_click(cx.listener(move |this, _, _, cx| this.insert_trailer(&author, cx)))
        });
        div()
            .id("co-authors")
            .debug_selector(|| "co-authors".into())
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
                    .justify_between()
                    .items_center()
                    .child(caption("Co-authored-by", theme))
                    .child(
                        icon_button("co-authors-close", Icon::X, "Close", theme).on_click(
                            cx.listener(|this, _, _, cx| {
                                this.authors_open = false;
                                cx.notify();
                            }),
                        ),
                    ),
            )
            .children(
                self.authors
                    .is_empty()
                    .then(|| caption("No recent repository authors loaded yet.", theme)),
            )
            .child(div().flex().flex_wrap().gap(px(4.)).children(recent))
            .child(
                div()
                    .flex()
                    .gap(px(4.))
                    .items_center()
                    .child(div().flex_1().min_w_0().child(self.author.clone()))
                    .child(
                        button("co-author-add", "Add", Tone::Neutral, theme)
                            .on_click(cx.listener(|this, _, _, cx| this.add_author(cx))),
                    ),
            )
            .children(
                self.author_error
                    .clone()
                    .map(|why| notice("co-author-error", why, Tone::Danger, theme)),
            )
            .into_any_element()
    }

    fn generated(&self, theme: &Theme) -> Vec<AnyElement> {
        let mut out = Vec::new();
        if let Some(made) = &self.generation {
            let mut facts = vec![made.model.clone(), made.context_source.clone()];
            if made.prompt_tokens > 0 {
                facts.push(format!("{} prompt tokens", made.prompt_tokens));
            }
            facts.push(if made.elapsed_ms >= 1000 {
                format!("{:.1}s", made.elapsed_ms as f64 / 1000.)
            } else {
                format!("{}ms", made.elapsed_ms)
            });
            if !made.budget.planned_by_harness {
                facts.push("budget estimated locally".into());
            }
            facts.retain(|fact| !fact.is_empty());
            out.push(caption(facts.join(" · "), theme).into_any_element());
            out.extend(made.warnings.iter().map(|warning| {
                remark(Icon::AlertTriangle, warning.clone(), Tone::Warn, theme).into_any_element()
            }));
        }
        out.extend(self.generation_error.clone().map(|why| {
            notice("commit-generate-error", why, Tone::Danger, theme).into_any_element()
        }));
        out
    }

    fn identity(&self, form: &Identity, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let (name, email) = (form.name.read(cx).text(), form.email.read(cx).text());
        let problem = identity_problem(&name, &email);
        let typed = !name.is_empty() || !email.is_empty();
        let say = match &form.error {
            Some(why) => Some(notice("identity-error", why.clone(), Tone::Danger, theme)),
            None => problem
                .filter(|_| typed)
                .map(|why| notice("identity-problem", why, Tone::Info, theme)),
        };
        let scopes = [
            (
                "identity-global",
                "Every repository (global)",
                IdentityScope::Global,
            ),
            ("identity-repo", "This repository only", IdentityScope::Repo),
        ]
        .map(|(id, label, scope)| {
            segment(id, label, form.scope == scope, theme).on_click(cx.listener(
                move |this, _, _, cx| {
                    if let Some(Problem::Identity(form)) = &mut this.problem {
                        form.scope = scope;
                        cx.notify();
                    }
                },
            ))
        });
        let save = match (form.saving, problem) {
            (true, _) => disabled_button("identity-save", "Saving…", "It is being saved.", theme),
            (_, Some(why)) => disabled_button("identity-save", "Save and commit", why, theme),
            _ => button("identity-save", "Save and commit", Tone::Primary, theme)
                .on_click(cx.listener(|this, _, window, cx| this.save_identity(window, cx))),
        };
        div()
            .id("identity")
            .debug_selector(|| "identity".into())
            .flex()
            .flex_none()
            .flex_col()
            .gap(px(6.))
            .p(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .child("Who should commits be recorded as?")
            .child(caption(
                "Git needs a name and an email for every commit. Nothing was committed yet.",
                theme,
            ))
            .child(form.name.clone())
            .child(form.email.clone())
            .child(segments("identity-scope", "Where to save it", theme).children(scopes))
            .children(say)
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .child(
                        button("identity-dismiss", "Not now", Tone::Neutral, theme)
                            .on_click(cx.listener(|this, _, window, cx| this.dismiss(window, cx))),
                    )
                    .child(save),
            )
            .into_any_element()
    }

    fn outcome(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<AnyElement> {
        match &self.problem {
            Some(Problem::Secrets {
                message,
                shown,
                quick,
            }) => {
                let (shown, quick) = (shown.clone(), *quick);
                Some(
                    notice("commit-secrets", message.clone(), Tone::Danger, theme)
                        .child(
                            button("commit-anyway", "Commit anyway", Tone::Danger, theme)
                                .tooltip(tip("Commit without the secret scan's approval. Anything credential-shaped stays in history even after it is removed."))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.problem = None;
                                    this.commit(quick, Some(shown.clone()), window, cx);
                                })),
                        )
                        .child(
                            button("commit-dismiss", "Dismiss", Tone::Neutral, theme).on_click(
                                cx.listener(|this, _, window, cx| this.dismiss(window, cx)),
                            ),
                        )
                        .into_any_element(),
                )
            }
            Some(Problem::Identity(form)) => Some(self.identity(form, theme, cx)),
            Some(Problem::Other(why)) => {
                let text = failure_line("Couldn't commit", why);
                Some(notice("commit-error", text, Tone::Danger, theme).into_any_element())
            }
            None => self.verdict.as_ref().map(|verdict| {
                let (shape, tone) = if verdict.checked {
                    (Icon::ShieldCheck, Tone::Muted)
                } else {
                    (Icon::ShieldAlert, Tone::Muted)
                };
                let tone = if verdict.status == PolicyStatus::Unchecked {
                    Tone::Warn
                } else {
                    tone
                };
                let detail = verdict_detail(verdict);
                div()
                    .id("commit-verdict")
                    .debug_selector(|| "commit-verdict".into())
                    .role(Role::Status)
                    .child(remark(shape, verdict_label(verdict), tone, theme))
                    .children((!detail.is_empty()).then(|| caption(detail, theme)))
                    .into_any_element()
            }),
        }
    }

    fn options(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let has_target = self.target.is_some();
        let locked = |id, label, why| disabled_button(id, label, why, theme).into_any_element();
        let why = "This commit is for another one.";
        let amend = if has_target {
            locked("commit-amend", "Amend", why)
        } else {
            let on = self.amending;
            checkbox("commit-amend", "Amend", Some(on), theme)
                .on_click(cx.listener(move |this, _, _, cx| this.set_amending(!on, cx)))
                .into_any_element()
        };
        let all = if has_target || self.amending {
            let why = if has_target {
                why
            } else {
                "An amend takes only staged files."
            };
            locked("commit-include", "Include unstaged", why)
        } else {
            let hint = "Stage remaining files and commit them together (quick commit)";
            checkbox(
                "commit-include",
                "Include unstaged",
                Some(self.include_unstaged),
                theme,
            )
            .aria_label("Include unstaged files in this commit")
            .tooltip(tip(hint))
            .on_click(cx.listener(|this, _, _, cx| {
                this.include_unstaged = !this.include_unstaged;
                cx.notify();
            }))
            .into_any_element()
        };
        let resolved = self.resolved();
        let (who, hint, ink): (SharedString, String, _) = match resolved.session() {
            Some(session) => {
                let name = session.display();
                let hint = format!("Commits will be attributed to {name}");
                (name.into(), hint, theme.text)
            }
            None if resolved.ambiguous => (
                "Unattributed (ambiguous)".into(),
                "Multiple agent sessions are running in this checkout — pick one or leave unattributed".into(),
                theme.warn,
            ),
            None => (
                "Unattributed".into(),
                "Commits will be recorded without agent session attribution".into(),
                theme.muted,
            ),
        };
        let attribution = if resolved.candidates.is_empty() {
            div()
                .id("commit-session")
                .debug_selector(|| "commit-session".into())
                .flex()
                .items_center()
                .gap(px(4.))
                .text_size(TEXT_META)
                .text_color(ink)
                .tooltip(tip(hint))
                .child(icon(Icon::Bot, px(11.), ink))
                .child(who)
        } else {
            button("commit-session", who, Tone::Neutral, theme)
                .aria_label("Commit session attribution")
                .text_color(ink)
                .tooltip(tip(hint))
                .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                    let resolved = this.resolved();
                    let none = if resolved.ambiguous {
                        "Unattributed (ambiguous)"
                    } else {
                        "Unattributed"
                    };
                    let mut entries = vec![MenuEntry::new(none, Attribution::Unattributed)
                        .checked(resolved.chosen.is_none())];
                    for (at, session) in resolved.candidates.iter().enumerate() {
                        let choice = Attribution::Session(session.id.clone());
                        entries.push(
                            MenuEntry::new(session.display(), choice)
                                .checked(resolved.chosen == Some(at)),
                        );
                    }
                    this.session_menu.open(
                        ("Commit session attribution", entries),
                        event.position(),
                        window,
                        cx,
                        |this| &mut this.session_menu,
                        |this, choice, _, cx| {
                            this.attribution = choice;
                            cx.notify();
                        },
                    );
                }))
        };
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .text_size(TEXT_META)
            .child(amend)
            .child(all)
            .child(
                checkbox("commit-skip-hooks", "Skip hooks", Some(self.skip_hooks), theme)
                    .aria_label("Skip Git hooks (--no-verify)")
                    .tooltip(tip("Bypass pre-commit and commit-msg Git hooks (--no-verify). Resets after commit."))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.skip_hooks = !this.skip_hooks;
                        cx.notify();
                    })),
            )
            .children(
                self.skip_hooks
                    .then(|| chip("--no-verify", Tone::Warn, theme)),
            )
            .child(
                checkbox("commit-sign-off", "Sign off", Some(self.sign_off), theme)
                    .aria_label("Add a Signed-off-by trailer (--signoff)")
                    .tooltip(tip("Add a Signed-off-by trailer with your Git name and email (--signoff). Stays on for this repository until you turn it off or switch."))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.sign_off = !this.sign_off;
                        cx.notify();
                    })),
            )
            .child(
                button("commit-signing", self.signing.label(), Tone::Neutral, theme)
                    .tooltip(tip("Whether to sign this commit with your Git signing key. Resets after commit."))
                    .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                        let entries = [Signing::Git, Signing::Sign, Signing::Unsigned]
                            .map(|one| {
                                MenuEntry::new(one.label(), one).checked(this.signing == one)
                            })
                            .into();
                        this.signing_menu.open(("Commit signing", entries),
                            event.position(),
                            window,
                            cx,
                            |this| &mut this.signing_menu,
                            |this, signing, _, cx| {
                                this.signing = signing;
                                cx.notify();
                            },
                        );
                    })),
            )
            .child(attribution)
    }

    fn submit_row(&self, theme: &Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let quick = self.is_quick();
        let files = self.hands.repo.read(cx).status_list();
        let count = if quick {
            files.len()
        } else {
            files.iter().filter(|file| file.is_staged).count()
        };
        let word = match &self.target {
            Some(target) if target.squash => "Squash",
            Some(_) => "Fixup",
            None if quick => "Commit all",
            None => "Commit",
        };
        let label = format!("{word} ({count})");
        let (key, all_key) = if cfg!(target_os = "macos") {
            ("⌘↵", "⌘⇧↵")
        } else {
            ("Ctrl+Enter", "Ctrl+Shift+Enter")
        };
        let hint = if let Some(target) = &self.target {
            let (kind, short) = (target.word(), target.short());
            format!("Create {kind}! commit targeting {short} ({key})")
        } else if self.amending && self.draft(cx).trim().is_empty() {
            format!("Amend previous commit keeping existing message ({key})")
        } else if quick {
            format!("Stage all changes and commit ({all_key})")
        } else {
            format!("Commit staged files ({key})")
        };
        let go = match self.blocked(quick, cx) {
            Some(why) => disabled_button("commit-submit", label, why, theme),
            None => button("commit-submit", label, Tone::Primary, theme)
                .tooltip(tip(hint))
                .on_click(cx.listener(|this, _, window, cx| this.commit(false, None, window, cx))),
        };
        let agent = match agent_blocked(self.hands.repo.read(cx)) {
            Some(why) => disabled_button("commit-agent", "Ask agent", why, theme),
            None => button("commit-agent", "Ask agent", Tone::Neutral, theme)
                .tooltip(tip(
                    "Ask Antigravity or Claude to quickly commit these changes",
                ))
                .on_click(cx.listener(|_, _, _, cx| cx.emit(AskAgent))),
        };
        div()
            .flex()
            .flex_none()
            .gap(px(6.))
            .child(go.flex_1().justify_center())
            .child(agent)
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let draft = self.draft(cx);
        let hint = if self.amending && draft.trim().is_empty() {
            Some(caption(
                "Keep existing message (--no-edit), or type a new message.",
                &theme,
            ))
        } else if self.amending && is_only_co_authors(&draft) {
            let text = "Add a commit subject above the Co-authored-by: trailer, or clear the box to keep the existing message.";
            Some(remark(Icon::AlertTriangle, text, Tone::Warn, &theme))
        } else {
            None
        };
        let target = self.target.as_ref().map(|target| {
            let kind = target.word();
            div()
                .id("commit-target")
                .debug_selector(|| "commit-target".into())
                .flex()
                .flex_none()
                .items_center()
                .gap(px(6.))
                .text_size(TEXT_META)
                .child(chip(format!("{kind}!"), Tone::Primary, &theme))
                .child(
                    div()
                        .font_family(CODE_FONT)
                        .child(target.short().to_string()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(theme.muted)
                        .child(target.summary.clone()),
                )
                .child(
                    icon_button(
                        "commit-target-clear",
                        Icon::X,
                        format!("Clear {kind} target"),
                        &theme,
                    )
                    .on_click(cx.listener(|this, _, _, cx| this.set_target(None, cx))),
                )
        });
        div()
            .id("commit-composer")
            .debug_selector(|| "commit-composer".into())
            .role(Role::Region)
            .aria_label("Commit changes")
            .flex()
            .flex_col()
            .flex_none()
            .max_h(gpui::relative(0.62))
            .overflow_y_scroll()
            .gap(px(6.))
            .p(px(8.))
            .child(self.head(&theme, cx))
            .children(self.preview_card(&theme, cx))
            .children(target)
            .child(
                div()
                    .key_context(COMPOSER)
                    .flex_none()
                    .on_action(
                        cx.listener(|this, _: &CommitAll, window, cx| this.commit_all(window, cx)),
                    )
                    .child(self.message.clone()),
            )
            .children(hint)
            .children(self.authors_open.then(|| self.authors(&theme, cx)))
            .children(self.generated(&theme))
            .children(self.hook.clone())
            .children(self.outcome(&theme, cx))
            .child(self.options(&theme, cx))
            .child(self.submit_row(&theme, cx))
            .children(self.signing_menu.draw())
            .children(self.session_menu.draw())
    }
}
