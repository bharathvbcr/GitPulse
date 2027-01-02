// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The files of a pull request and the review written on them.

use super::*;
use crate::model::handoff::{open_threads, threads_message};
use crate::model::pr_task::Subject;
use crate::model::viewed::SyncError;
use crate::view::check::{add_task, pr_ref};
use crate::view::parts::panel;
use crate::view::patch::Shown;
use crate::wire::PullRequestFilesPage;

type Read = (
    Option<PullRequestDiff>,
    Option<PullRequestFilesPage>,
    Option<String>,
);

impl PullView {
    pub(super) fn patch_head(&self) -> PatchHead {
        let Some(pr) = self.pr() else {
            return PatchHead::Same;
        };
        if self.files.diff.is_none() && !self.files.listed {
            return PatchHead::Same;
        }
        if self.files.of.as_ref() != Some(&pr.head_oid) {
            return PatchHead::Other;
        }
        match &self.files.diff {
            Some(diff) => patch_head(&diff.head_oid, &pr.head_oid),
            None => PatchHead::Unknown,
        }
    }

    pub(super) fn read_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let turn = self.files.turn.next();
        self.files.now = turn;
        let (number, head) = (self.number, self.head());
        self.files.loading = true;
        self.files.error = None;
        self.files.paging = false;
        self.files.reading.clear();
        // Asked for once: a failure waits for the person to try again.
        self.files.of = Some(head);
        cx.notify();
        self.read_in(
            window,
            cx,
            move |link| -> Result<Read, String> {
                let (b, repo) = (&link.backend, &link.repo);
                let page = || {
                    b.pr_files(repo, number, 1)
                        .map(|page| (!page.files.is_empty()).then_some(page))
                };
                let list = format!("the files of #{number}");
                match b.pr_diff(repo, number) {
                    Ok(diff) if diff.truncated => Ok(match page() {
                        Ok(page) => (Some(diff), page, None),
                        Err(why) => (Some(diff), None, Some(failure("list", &list, &why))),
                    }),
                    Ok(diff) => Ok((Some(diff), None, None)),
                    // GitHub sends no diff that is too large; it may still list
                    // the files.
                    Err(why) => match page() {
                        Ok(Some(page)) => Ok((None, Some(page), None)),
                        _ => Err(failure("load", &format!("#{number} files"), &why)),
                    },
                }
            },
            move |this, answer, window, cx| {
                if this.files.turn.is_current(turn) {
                    this.files_arrived(answer, window, cx);
                }
            },
        );
    }

    fn files_arrived(
        &mut self,
        answer: Result<Read, String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.files.loading = false;
        let (diff, page, page_error) = match answer {
            Ok(read) => read,
            Err(why) => {
                self.files.error = Some(why);
                return;
            }
        };
        let mut list = Vec::new();
        self.files.listed = page.is_some();
        match &page {
            Some(page) => append_files(&mut list, &page.files),
            None => {
                list = diff
                    .as_ref()
                    .map(|d| split_patch(&d.patch))
                    .unwrap_or_default()
            }
        }
        self.files.list = Rc::new(list);
        self.files.page = page.as_ref().map_or(0, |page| page.page as u32);
        self.files.more = page.is_some_and(|page| page.has_more);
        self.files.page_error = page_error;
        self.files.failed.clear();
        let moved = match (&diff, self.pr()) {
            (Some(diff), Some(pr)) => patch_head(&diff.head_oid, &pr.head_oid) == PatchHead::Other,
            _ => false,
        };
        self.files.diff = diff;
        self.match_viewed();
        let guessed = self
            .triage
            .value()
            .is_none_or(|report| matches!(report.diff.source.as_str(), "empty" | "pr_paths"));
        if guessed && !self.files.list.is_empty() {
            self.read_triage(window, cx);
        }
        if moved {
            self.load(window, cx);
        }
    }

    fn read_more_files(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.files.loading || self.files.paging || !self.files.listed || !self.files.more {
            return;
        }
        // Another read of the files makes this page useless.
        let turn = self.files.now;
        let (number, page) = (self.number, self.files.page + 1);
        self.files.paging = true;
        self.files.page_error = None;
        cx.notify();
        self.read_in(
            window,
            cx,
            move |link| {
                let read = link.backend.pr_files(&link.repo, number, page);
                read.map_err(|why| failure("list", &format!("the files of #{number}"), &why))
            },
            move |this, answer, _, _| {
                if this.files.now != turn {
                    return;
                }
                this.files.paging = false;
                match answer {
                    Ok(next) => {
                        append_files(Rc::make_mut(&mut this.files.list), &next.files);
                        this.files.page = page;
                        this.files.more = next.has_more;
                        this.match_viewed();
                    }
                    Err(why) => this.files.page_error = Some(why),
                }
            },
        );
    }

    fn read_file(&mut self, path: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.files.loading || !self.files.listed || !self.files.reading.insert(path.clone()) {
            return;
        }
        self.files.failed.remove(&path);
        let (turn, number, wanted) = (self.files.now, self.number, path.clone());
        cx.notify();
        self.read_in(
            window,
            cx,
            move |link| {
                let read = link.backend.pr_file_diff(&link.repo, number, &wanted);
                let read = read.and_then(|diff| match diff.found {
                    true => Ok(diff),
                    false => Err("GitHub's diff has no section for this file.".into()),
                });
                read.map_err(|why| failure("load", &wanted, &why))
            },
            move |this, answer, _, _| {
                if this.files.now != turn {
                    return;
                }
                this.files.reading.remove(&path);
                match answer {
                    Ok(diff) => {
                        let files: &mut Vec<PatchFile> = Rc::make_mut(&mut this.files.list);
                        fill_file(files, &diff)
                    }
                    Err(why) => {
                        this.files.failed.insert(path, why);
                    }
                }
            },
        );
    }

    pub(super) fn read_commits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let head = self.head();
        if self.commits_of.as_ref() == Some(&head) {
            return;
        }
        self.commits_of = Some(head.clone());
        let number = self.number;
        self.read_in(
            window,
            cx,
            move |link| link.backend.pr_commits(&link.repo, number),
            move |this, answer, _, _| {
                if this.commits_of.as_ref() != Some(&head) {
                    return;
                }
                match answer {
                    Ok(report) => {
                        this.commits = report.commits;
                        this.commits_cut = report.truncated;
                    }
                    // The files are whole without it; only the choice of
                    // commits is missing, and it is offered on the next visit.
                    Err(_) => this.commits_of = None,
                }
            },
        );
    }

    pub(super) fn show_span(
        &mut self,
        span: Option<Span>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let turn = self.picked.turn.next();
        self.picked.error = None;
        cx.notify();
        let Some(mut span) = span else {
            self.picked.span = None;
            self.picked.files = None;
            self.picked.reading = false;
            return;
        };
        if let Some(pr) = self.pr() {
            if span.base.is_empty() {
                span.base = pr.base_ref.clone();
            }
            if span.head.is_empty() {
                span.head = pr.head_oid.clone();
            }
        }
        if span.base.is_empty() || span.head.is_empty() {
            return;
        }
        self.picked.reading = true;
        let wanted = span.clone();
        self.read_in(
            window,
            cx,
            move |link| {
                let (base, head) = (&wanted.base, &wanted.head);
                let read = link.backend.pr_compare(&link.repo, base, head);
                read.map_err(|why| {
                    let named = format!("{}...{}", short_hash(base), short_hash(head));
                    failure("compare", &named, &why)
                })
            },
            move |this, answer, _, _| {
                if !this.picked.turn.is_current(turn) {
                    return;
                }
                this.picked.reading = false;
                match answer {
                    Ok(compared) => {
                        let mut files = Vec::new();
                        append_files(&mut files, &compared.files);
                        this.picked.files = Some(Rc::new(files));
                        this.picked.cut = compared.truncated;
                        this.picked.span = Some(span);
                    }
                    Err(why) => {
                        this.picked.error = Some(why);
                        this.picked.span = None;
                        this.picked.files = None;
                    }
                }
            },
        );
    }

    // Viewed files.

    pub(super) fn read_viewed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let head = self.head();
        if self.viewed_of.as_ref() == Some(&head) {
            return;
        }
        self.viewed_of = Some(head);
        let scope = format!("pr:{}:{}", self.desk.link.repo, self.number);
        let local = LocalMarks::new(self.desk.link.prefs.clone(), scope);
        self.viewed = Some(ViewedSync::new(local));
        self.match_viewed();
        self.load_viewed(window, cx);
    }

    fn load_viewed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(sync) = self.viewed.as_mut() else {
            return;
        };
        sync.start();
        let (number, of) = (self.number, self.viewed_of.clone());
        cx.notify();
        self.read_in(
            window,
            cx,
            move |link| link.backend.viewed_files(&link.repo, number),
            move |this, answer, window, cx| {
                if this.viewed_of != of {
                    return;
                }
                let next = this.viewed.as_mut().and_then(|sync| sync.loaded(answer));
                this.write_viewed(next, window, cx);
            },
        );
    }

    /// Sends a mark to GitHub, then the next one that waits.
    fn write_viewed(&mut self, write: Option<Write>, window: &mut Window, cx: &mut Context<Self>) {
        let (Some(write), Some(pr)) = (write, self.pr()) else {
            return;
        };
        let (number, repository) = (self.number, pr.repository.clone());
        let (of, path) = (self.viewed_of.clone(), write.path.clone());
        self.read_in(
            window,
            cx,
            move |link| {
                let action = PrAction::SetFileViewed {
                    number,
                    pull_request_id: write.pull_request_id,
                    path: write.path,
                    viewed: write.viewed,
                };
                let sent = link.backend.pr_action(&link.repo, &action, &repository);
                sent.map(|_| ()).map_err(|why| why.message)
            },
            move |this, answer, window, cx| {
                if this.viewed_of != of {
                    return;
                }
                let next = this.viewed.as_mut().and_then(|s| s.wrote(&path, answer));
                this.write_viewed(next, window, cx);
            },
        );
    }

    /// Tells the marks which content each file has now.
    fn match_viewed(&mut self) {
        let files = self.files.list.iter().filter(|file| !file.sha.is_empty());
        let shas: BTreeMap<String, String> =
            files.map(|f| (f.path.clone(), f.sha.clone())).collect();
        if let Some(sync) = self.viewed.as_mut() {
            sync.reconcile(shas);
        }
    }

    pub(super) fn hear_patch(
        &mut self,
        word: PatchWord,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match word {
            PatchWord::Add(note) => {
                let warning = self
                    .comments
                    .as_mut()
                    .and_then(|comments| comments.add(note, now_ms()));
                self.warn(warning);
            }
            PatchWord::Remove(id) => {
                let warning = self.comments.as_mut().and_then(|c| c.remove(&id));
                self.warn(warning);
            }
            PatchWord::Viewed { path, viewed, sha } => {
                let sync = self.viewed.as_mut();
                let write = sync.and_then(|sync| sync.toggle(&path, viewed, &sha));
                self.write_viewed(write, window, cx);
            }
            PatchWord::LoadFile(path) => self.read_file(path, window, cx),
            PatchWord::Show(span) => self.show_span(span, window, cx),
        }
        cx.notify();
    }

    /// Hands the next batch of comments to an agent. What GitHub gets is a
    /// review, which is a button of its own.
    fn send_notes(&mut self, to: AgentTarget, cx: &mut Context<Self>) {
        let Some(next) = self.progress.next(self.notes(), self.number) else {
            return;
        };
        self.hand_over(next.batch.text.clone(), to, cx);
        if to == AgentTarget::Terminal {
            self.progress.record(&next);
        }
        cx.notify();
    }

    fn add_threads_task(&mut self, cx: &mut Context<Self>) {
        let (Some(pr), Some(report)) = (self.pr().cloned(), self.threads.value().cloned()) else {
            return;
        };
        self.adding_task = true;
        self.problem = None;
        let subject = Subject::Threads {
            threads: report.threads,
            truncated: report.truncated,
        };
        add_task(
            self,
            pr_ref(&pr, &report.head_oid),
            subject,
            cx,
            |this, why| {
                this.adding_task = false;
                this.problem = why.map(Problem::from);
            },
        );
        cx.notify();
    }

    fn threads_text(&self) -> String {
        let (Some(pr), Some(report)) = (self.pr(), self.threads.value()) else {
            return String::new();
        };
        let pr = PullRequestDetail {
            head_oid: report.head_oid.clone(),
            ..pr.clone()
        };
        threads_message(&pr, &report.threads, report.truncated)
    }

    // Drawing.

    fn shown(&self, pr: &PullRequestDetail, cx: &App) -> Shown {
        let annotations = if self.patch_head() == PatchHead::Other {
            Vec::new()
        } else {
            let views = pr
                .checks
                .iter()
                .filter_map(|c| self.checks.get(&check_key(c)));
            views
                .flat_map(|(view, _)| view.read(cx).annotations().to_vec())
                .collect()
        };
        let span = self.picked.span.clone();
        let some = self.picked.files.is_some();
        let cut = if some {
            self.picked.cut.then_some(None)
        } else {
            let diff = self.files.diff.as_ref();
            diff.filter(|diff| diff.truncated && !self.files.listed)
                .map(|diff| Some(diff.total_bytes))
        };
        let threads = self.threads.value().into_iter().flat_map(|t| &t.threads);
        Shown {
            scope: self.scope(),
            at: span
                .as_ref()
                .map_or(pr.head_oid.clone(), |s| s.head.clone()),
            files: self.picked.files.clone().unwrap_or(self.files.list.clone()),
            reading: self.files.reading.clone(),
            failed: if some {
                BTreeMap::new()
            } else {
                self.files.failed.clone()
            },
            cut,
            comments: self.notes().to_vec(),
            can_comment: !some && !self.files.loading && self.patch_head() != PatchHead::Other,
            threads: threads
                .filter_map(|t| Some((t.clone(), self.cards.get(&t.id)?.0.clone())))
                .collect(),
            viewed: self
                .viewed
                .as_ref()
                .filter(|_| !some)
                .map(ViewedSync::shown),
            commits: self.commits.clone(),
            commits_cut: self.commits_cut,
            span,
            span_reading: self.picked.reading,
            annotations,
        }
    }

    fn notes_bar(
        &mut self,
        pr: &PullRequestDetail,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        let count = self.notes().len();
        if count == 0 {
            return None;
        }
        let s = if count == 1 { "" } else { "s" };
        let next = self.progress.next(self.notes(), self.number);
        let send = match &next {
            Some(next) if next.batch.count > 1 => format!(
                "Send batch {} of {} ({} of {count} review comments) to agent",
                next.batch.index + 1,
                next.batch.count,
                next.batch.comments.len()
            ),
            _ => format!("Send {count} review comment{s} to agent"),
        };
        let open = pr.state == "OPEN";
        let off = self.blocked();
        let mut out = panel(theme).child(
            line()
                .child(chip(format!("{count} comment{s} anchored"), Tone::Info, theme))
                .when(open, |this| {
                    this.child(
                        press(
                            "notes-review",
                            "Submit review to GitHub",
                            Tone::Primary,
                            off,
                            theme,
                            cx,
                            |this: &mut Self, _, cx| {
                                this.files_form = !this.files_form;
                                cx.notify();
                            },
                        )
                        .aria_expanded(self.files_form),
                    )
                })
                .child(button("notes-agent", send, Tone::Neutral, theme).on_click(
                    cx.listener(|this, _, _, cx| this.send_notes(AgentTarget::Terminal, cx)),
                ))
                .child(button("notes-manvi", "Send to Manvi", Tone::Neutral, theme).on_click(
                    cx.listener(|this, _, _, cx| this.send_notes(AgentTarget::Manvi, cx)),
                ))
                .child(press(
                    "notes-clear",
                    "Clear",
                    Tone::Danger,
                    off,
                    theme,
                    cx,
                    move |this: &mut Self, window, cx| {
                        let message = format!("{count} unsent review comment{s} will be discarded. They are only kept on this computer and cannot be brought back.");
                        this.discard(
                            true,
                            "Discard review comments?",
                            &message,
                            "Discard",
                            window,
                            cx,
                            |this, _, cx| {
                                let warning = this.comments.as_mut().and_then(Comments::clear);
                                this.warn(warning);
                                this.files_form = false;
                                cx.notify();
                            },
                        );
                    },
                )),
        );
        if open && self.files_form {
            let verdict = self.files_verdict;
            let choice = |id: &'static str, label: &'static str, to, cx: &mut Context<Self>| {
                segment(id, label, verdict == to, theme).on_click(cx.listener(
                    move |this, _, _, cx| {
                        this.files_verdict = to;
                        cx.notify();
                    },
                ))
            };
            let verdicts = segments("verdicts", "Review verdict", theme)
                .child(choice(
                    "verdict-comment",
                    "Comment",
                    PrReviewVerdict::Comment,
                    cx,
                ))
                .child(choice(
                    "verdict-approve",
                    "Approve",
                    PrReviewVerdict::Approve,
                    cx,
                ))
                .child(choice(
                    "verdict-changes",
                    "Request changes",
                    PrReviewVerdict::RequestChanges,
                    cx,
                ));
            let moved = self.patch_head() == PatchHead::Other;
            let off = off.or(moved.then_some("The files shown are from another commit"));
            out = out
                .child(line().child(verdicts).child(caption(
                    format!("Pinned to {}", short_hash(&pr.head_oid)),
                    theme,
                )))
                .child(self.review.clone())
                .child(
                    line()
                        .justify_end()
                        .child(
                            button("notes-cancel", "Cancel", Tone::Neutral, theme).on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.files_form = false;
                                    cx.notify();
                                }),
                            ),
                        )
                        .child(press(
                            "notes-submit",
                            format!("Submit review ({count} inline comment{s})"),
                            Tone::Primary,
                            off,
                            theme,
                            cx,
                            |this: &mut Self, window, cx| {
                                let verdict = this.files_verdict;
                                this.submit_review(verdict, true, window, cx)
                            },
                        )),
                );
        }
        Some(out)
    }

    fn viewed_notice(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Stateful<gpui::Div>> {
        let sync = self.viewed.as_ref()?;
        let here = sync.shown().local_only.len();
        let error = sync.error.as_ref().map(|error| match error {
            SyncError::Read(why) => failure("read", "the viewed files from GitHub", why),
            SyncError::Write(why) => failure("save", "a viewed file on GitHub", why),
        });
        if error.is_none() && here == 0 {
            return None;
        }
        let synced = sync.is_synced();
        let mut said: Vec<String> = error.into_iter().collect();
        if here > 0 {
            let files = if here == 1 { "file is" } else { "files are" };
            said.push(format!(
                "{here} viewed {files} marked only on this computer."
            ));
        } else if !synced {
            said.push("Files you mark are kept on this computer.".into());
        }
        let shown = notice("viewed-notice", said.join(" "), Tone::Warn, theme);
        Some(if synced && here > 0 {
            shown.child(
                button("viewed-send", "Mark on GitHub", Tone::Neutral, theme).on_click(
                    cx.listener(|this, _, window, cx| {
                        let next = this.viewed.as_mut().and_then(ViewedSync::send_local);
                        this.write_viewed(next, window, cx);
                        cx.notify();
                    }),
                ),
            )
        } else if !synced {
            shown.child(press(
                "viewed-retry",
                "Try again",
                Tone::Neutral,
                sync.loading.then_some("The marks are being read"),
                theme,
                cx,
                |this: &mut Self, window, cx| this.load_viewed(window, cx),
            ))
        } else {
            shown
        })
    }

    pub(super) fn files_tab(
        &mut self,
        pr: &PullRequestDetail,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let mut out = column()
            .gap(px(10.))
            .children(self.threads_failed(theme, cx));
        if let Some(report) = self.threads.value() {
            if report.truncated {
                let text = format!(
                    "Showing {} of {} review threads; the rest are on GitHub.",
                    report.threads.len(),
                    report.total_count
                );
                out = out.child(caption(text, theme));
            }
            let open = open_threads(&report.threads).len();
            if open > 0 {
                let word = if open == 1 { "thread" } else { "threads" };
                let empty = self.threads_text().is_empty();
                let empty = empty.then_some("The threads hold no text");
                out = out.child(
                    line()
                        .child(format!("{open} open review {word}"))
                        .child(press(
                            "threads-task",
                            "Add to tasks",
                            Tone::Neutral,
                            self.adding_task.then_some("The task is being added"),
                            theme,
                            cx,
                            |this: &mut Self, _, cx| this.add_threads_task(cx),
                        ))
                        .child(press(
                            "threads-agent",
                            "Send to agent",
                            Tone::Neutral,
                            empty,
                            theme,
                            cx,
                            |this: &mut Self, _, cx| {
                                this.hand_over(this.threads_text(), AgentTarget::Terminal, cx)
                            },
                        ))
                        .child(press(
                            "threads-manvi",
                            "Send to Manvi",
                            Tone::Neutral,
                            empty,
                            theme,
                            cx,
                            |this: &mut Self, _, cx| {
                                this.hand_over(this.threads_text(), AgentTarget::Manvi, cx)
                            },
                        )),
                );
            }
        }
        let other = self.patch_head() == PatchHead::Other;
        if !pr.head_oid.is_empty() {
            self.ai
                .update(cx, |ai, cx| ai.show(&pr.head_oid, !other, cx));
            out = out.child(self.ai.clone());
        }
        let has = self.files.diff.is_some() || self.files.listed;
        if let Some(why) = self.files.error.clone() {
            out = out.child(retry(
                "files-failed",
                why,
                theme,
                cx,
                |this: &mut Self, window, cx| this.read_files(window, cx),
            ));
            if !has {
                return out.children(self.thread_cards());
            }
        }
        if !has {
            return out.child(loading("files-loading", "Loading files…", theme, cx));
        }
        out = out.children(self.notes_bar(pr, theme, cx));
        if self.files.listed {
            let count = self.files.list.len();
            let why = if self.files.diff.is_some() {
                "This diff is too large to load whole"
            } else {
                "GitHub did not send this diff whole"
            };
            let rest = if !self.files.more && (count as u64) < pr.changed_files {
                " GitHub lists no more than these; open it there for the rest."
            } else {
                ""
            };
            let text = format!(
                "{why}, so its files load separately. Listing {count} of {} files.{rest}",
                pr.changed_files
            );
            let more = self.files.more.then(|| {
                let (label, off) = if self.files.paging {
                    ("Loading…", Some("More files are being listed"))
                } else {
                    ("List more files", None)
                };
                press(
                    "files-more",
                    label,
                    Tone::Neutral,
                    off,
                    theme,
                    cx,
                    |this: &mut Self, window, cx| this.read_more_files(window, cx),
                )
            });
            out = out.child(notice("files-listed", text, Tone::Info, theme).children(more));
        }
        if let Some(why) = self.files.page_error.clone() {
            out = out.child(retry(
                "files-page-failed",
                why,
                theme,
                cx,
                |this: &mut Self, window, cx| {
                    if this.files.listed {
                        this.read_more_files(window, cx)
                    } else {
                        this.read_files(window, cx)
                    }
                },
            ));
        }
        out = out.children(self.viewed_notice(theme, cx));
        let current = self.files.of.as_ref() == Some(&pr.head_oid);
        if other && current {
            let text = format!(
                "These files are at {} and the pull request was read at {}. Inline comments wait until both are of one commit.",
                short_hash(self.files.diff.as_ref().map_or("", |diff| &diff.head_oid)),
                short_hash(&pr.head_oid)
            );
            out = out.child(notice("files-moved", text, Tone::Warn, theme).child(press(
                "files-moved-refresh",
                "Refresh",
                Tone::Neutral,
                self.blocked(),
                theme,
                cx,
                |this: &mut Self, window, cx| {
                    this.files.of = None;
                    this.refresh(window, cx);
                },
            )));
        } else if self.patch_head() == PatchHead::Unknown {
            let again = self.files.diff.is_some().then(|| {
                button("files-again", "Read files again", Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, window, cx| this.read_files(window, cx)))
            });
            out = out.child(
                notice("files-unknown", "Couldn't tell which commit these files were read at, so an inline comment could land on the wrong line if there was a push just now.", Tone::Info, theme)
                    .children(again),
            );
        }
        if let Some(why) = self.picked.error.clone() {
            out = out.child(notice("span-failed", why, Tone::Danger, theme).child(
                button("span-dismiss", "Dismiss", Tone::Neutral, theme).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.picked.error = None;
                        cx.notify();
                    },
                )),
            ));
        }
        let shown = self.shown(pr, cx);
        self.patch.update(cx, |patch, cx| patch.set(shown, cx));
        out.child(self.patch.clone())
    }
}
