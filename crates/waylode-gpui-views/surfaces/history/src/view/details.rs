// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The commit the lists point at: who, when, what changed, and what can be
//! done from it.

use std::collections::HashMap;
use std::time::Duration;

use gpui::{
    div, list, prelude::*, px, relative, uniform_list, AnyElement, Context, ListAlignment,
    ListHorizontalSizingBehavior, ListState, Role, SharedString, UniformListScrollHandle, Window,
};
use waylode_gpui_views::kit::load::{Load, Turn};
use waylode_gpui_views::kit::markdown::{self, Block};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, empty, failure as failed, icon_button, link, loading, row_id, segment,
    segments, tip, Tone,
};
use waylode_gpui_views::kit::{format, icon, Destination, Icon, SurfaceEvent, Theme};

use super::graph::disc;
use super::review::Asked;
use super::{suspect_chip, HistoryView, NoGhost, PaneEdge, PaneGrow, PaneShrink, Target, PANE};
use crate::model::files::{self, LineKind};
use crate::model::lists::{self, HistoryList};
use crate::model::{failure, filter, pane, provenance, pull, short, suspects, words};
use crate::wire::{CommitDetails, CommitSignatureCheck, ProvenanceFreshness};

/// The first lines of a diff, split and told apart once.
pub(super) struct Preview {
    lines: Vec<SharedString>,
    kinds: Vec<LineKind>,
    /// The longest line, which sets how far the preview scrolls sideways.
    widest: usize,
    /// More lines than the preview shows.
    cut: bool,
    /// The host itself stopped reading.
    short: Option<String>,
}

impl Preview {
    fn new(payload: crate::wire::DiffPayload) -> Self {
        let (lines, cut) = files::preview(&payload.text);
        let widest = (0..lines.len())
            .max_by_key(|at| lines[*at].len())
            .unwrap_or(0);
        Self {
            kinds: files::line_kinds(&lines),
            widest,
            cut,
            short: payload.truncated.then(|| {
                payload
                    .truncation_reason
                    .unwrap_or_else(|| "the diff is too large".into())
            }),
            lines: lines
                .iter()
                .map(|line| SharedString::from(line.replace('\t', "    ")))
                .collect(),
        }
    }
}

pub(super) struct Details {
    /// The commit everything here is about.
    commit: Option<String>,
    turn: Turn,
    pub load: Load<CommitDetails>,
    body: Vec<Block>,
    signature: Load<CommitSignatureCheck>,
    provenance: Option<ProvenanceFreshness>,
    /// Which parent of a merge the files are against, from 1.
    parent: Option<usize>,
    pub file: Option<String>,
    diff: Load<Preview>,
    diff_turn: Turn,
    diff_scroll: UniformListScrollHandle,
    files: ListState,
    /// Checks of tags, which are run when asked for.
    tags: HashMap<String, Load<CommitSignatureCheck>>,
    pub asked: Asked,
    pub resizing: bool,
}

impl Default for Details {
    fn default() -> Self {
        Self {
            commit: None,
            turn: Turn::default(),
            load: Load::default(),
            body: Vec::new(),
            signature: Load::default(),
            provenance: None,
            parent: None,
            file: None,
            diff: Load::default(),
            diff_turn: Turn::default(),
            diff_scroll: UniformListScrollHandle::new(),
            files: ListState::new(0, ListAlignment::Top, px(200.)),
            tags: HashMap::new(),
            asked: Asked::default(),
            resizing: false,
        }
    }
}

impl HistoryView {
    pub(super) fn read_details(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.read_details_after(Duration::ZERO, window, cx);
    }

    /// Reads the current commit, once `wait` has passed without another one.
    pub(super) fn read_details_after(
        &mut self,
        wait: Duration,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.details.commit != self.current {
            // Late answers about the last commit must not land on this one.
            self.details = Details {
                commit: self.current.clone(),
                turn: self.details.turn,
                diff_turn: self.details.diff_turn,
                tags: std::mem::take(&mut self.details.tags),
                resizing: self.details.resizing,
                ..Details::default()
            };
        }
        let turn = self.details.turn.next();
        self.details.diff_turn.next();
        if self.current.is_none() {
            return;
        }
        self.details.load.start();
        self.details.diff.start();
        cx.notify();
        if wait.is_zero() {
            return self.read_commit(turn, window, cx);
        }
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.details.turn.is_current(turn) {
                    this.read_commit(turn, window, cx);
                }
            });
        })
        .detach();
    }

    fn read_commit(&mut self, turn: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(commit) = self.current.clone() else {
            return;
        };
        let (id, parent) = (commit.clone(), self.details.parent);
        self.read(
            window,
            cx,
            move |backend, repo| {
                let details = backend.commit_details(repo, &id, parent)?;
                let body = markdown::parse(&details.body).0;
                Ok((details, body))
            },
            move |this, answer, window, cx| {
                if !this.details.turn.is_current(turn) {
                    return;
                }
                cx.notify();
                let answer = answer.map(|(details, body)| {
                    this.details.body = body;
                    this.details.files.reset(details.changed_files.len() + 1);
                    details
                });
                let known = answer.is_ok();
                this.details.load.finish(answer);
                if this.details.files.item_count() == 0 {
                    this.details.files.reset(1);
                }
                if known {
                    this.check_signature(turn, window, cx);
                }
            },
        );
        let id = commit;
        self.read(
            window,
            cx,
            move |backend, repo| backend.provenance_freshness(repo, &id, None),
            move |this, answer, _, cx| {
                if this.details.turn.is_current(turn) {
                    // No record to read says nothing about the commit.
                    this.details.provenance = answer.ok();
                    cx.notify();
                }
            },
        );
        self.read_diff(window, cx);
    }

    fn check_signature(&mut self, turn: u64, window: &mut Window, cx: &mut Context<Self>) {
        let Some(commit) = self.current.clone() else {
            return;
        };
        self.details.signature.start();
        self.read(
            window,
            cx,
            move |backend, repo| backend.verify_commit_signature(repo, &commit),
            move |this, answer, _, cx| {
                if this.details.turn.is_current(turn) {
                    this.details.signature.finish(answer);
                    cx.notify();
                }
            },
        );
    }

    fn read_diff(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(commit) = self.current.clone() else {
            return;
        };
        let turn = self.details.diff_turn.next();
        self.details.diff.start();
        cx.notify();
        let (file, parent) = (self.details.file.clone(), self.details.parent);
        self.read(
            window,
            cx,
            move |backend, repo| {
                let diff = match &file {
                    Some(path) => backend.commit_file_diff(repo, &commit, path, false, parent),
                    None => backend.commit_diff(repo, &commit, false, parent),
                }?;
                Ok(Preview::new(diff))
            },
            move |this, answer, _, cx| {
                if this.details.diff_turn.is_current(turn) {
                    this.details.diff.finish(answer);
                    cx.notify();
                }
            },
        );
    }

    /// Shows the changes of one file, or of the whole commit.
    pub(super) fn show_file(
        &mut self,
        file: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.details.file != file {
            self.details.file = file;
            self.details.diff = Load::Idle;
            self.details.diff_scroll = UniformListScrollHandle::new();
        }
        self.read_diff(window, cx);
    }

    fn compare_with(&mut self, parent: usize, window: &mut Window, cx: &mut Context<Self>) {
        if self.details.parent.unwrap_or(1) != parent {
            self.details.parent = Some(parent);
            self.details.file = None;
            self.details.diff = Load::Idle;
            self.read_details(window, cx);
        }
    }

    fn verify_tag(&mut self, name: String, window: &mut Window, cx: &mut Context<Self>) {
        let check = self.details.tags.entry(name.clone()).or_default();
        if check.is_loading() {
            return;
        }
        check.start();
        cx.notify();
        let tag = name.clone();
        self.read(
            window,
            cx,
            move |backend, repo| backend.verify_tag_signature(repo, &tag),
            move |this, answer, _, cx| {
                if let Err(problem) = &answer {
                    cx.emit(SurfaceEvent::error(failure::failure_line(
                        &format!("Couldn't verify the signature of {name}"),
                        problem,
                    )));
                }
                this.details.tags.entry(name).or_default().finish(answer);
                cx.notify();
            },
        );
    }

    /// The current commit as the actions name it.
    pub(super) fn current_target(&self) -> Option<Target> {
        let id = self.current.clone()?;
        let row = self.current_row().map(|(_, row)| row);
        let read = self.details.load.value();
        let summary = match (row, read) {
            (Some(row), _) => row.summary.clone(),
            (None, Some(read)) => read.summary.clone(),
            _ => String::new(),
        };
        let author = match (row, read) {
            (Some(row), _) => row.author_name.clone(),
            (None, Some(read)) => read.author_name.clone(),
            _ => String::new(),
        };
        Some(Target {
            label: lists::label_for(self.pinned.as_ref(), Some(&id)).map(str::to_string),
            batch: Vec::new(),
            id,
            summary,
            author,
        })
    }

    pub(super) fn render_details(
        &mut self,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let target = self.current_target()?;
        let room = window.viewport_size().height.as_f32();
        let height = pane::fit(self.pane, room);
        let accent = theme.accent;
        let edge = div()
            .id("commit-pane-edge")
            .debug_selector(|| "commit-pane-edge".into())
            .key_context(PANE)
            .role(Role::Splitter)
            .aria_label("Resize the commit details pane")
            .aria_numeric_value(f64::from(height))
            .aria_min_numeric_value(f64::from(pane::MIN))
            .aria_max_numeric_value(f64::from(pane::fit(pane::MAX, room)))
            .focusable()
            .tab_stop(true)
            .flex_none()
            .h(px(6.))
            .border_t_1()
            .border_color(theme.border)
            .cursor_row_resize()
            .hover(move |style| style.bg(accent.opacity(0.4)))
            .focus_visible(move |style| style.bg(accent.opacity(0.5)))
            .tooltip(tip("Drag to resize · ↑/↓ to nudge"))
            .on_drag(PaneEdge, |_, _, _, cx| cx.new(|_| NoGhost))
            .on_action(cx.listener(move |this, _: &PaneGrow, _, cx| {
                this.resize_pane(height + pane::STEP, room, cx);
                this.keep_pane(cx);
            }))
            .on_action(cx.listener(move |this, _: &PaneShrink, _, cx| {
                this.resize_pane(height - pane::STEP, room, cx);
                this.keep_pane(cx);
            }));
        Some(
            div()
                .id("commit-details")
                .debug_selector(|| "commit-details".into())
                .role(Role::Region)
                .aria_label("Commit details")
                .flex()
                .flex_col()
                .flex_none()
                .h(px(height))
                .min_h_0()
                .overflow_hidden()
                .child(edge)
                .child(self.render_head(&target, theme, cx))
                .children(self.render_session(theme))
                .children(self.render_verdict(&target.id, theme))
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_h_0()
                        .child(self.render_files(theme, cx))
                        .child(self.render_diff(theme, cx)),
                )
                .into_any_element(),
        )
    }

    fn render_head(
        &self,
        target: &Target,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let details = self.details.load.value();
        let row = self.current_row().map(|(_, row)| row);
        let mark = self.suspects.marks.get(&target.id);
        let filtered =
            mark.is_some() || !filter::normalized(&self.query).is_empty() || self.branch.is_some();
        let off_graph = row.is_none() && self.page().is_some();
        let unlisted = off_graph.then(|| {
            let (word, title) = if filtered {
                (
                    "Not in the loaded graph",
                    "The loaded graph does not draw this commit: the commit filter or the page size leaves it out. It stays selected because it was chosen from HEAD's moves or Suspects.",
                )
            } else {
                (
                    "Not in the graph",
                    "The loaded graph does not draw this commit. It was selected from HEAD's moves (the reflog); a reset or amend may have left it reachable only from there, or the page size leaves it out.",
                )
            };
            div()
                .id("commit-unlisted")
                .debug_selector(|| "commit-unlisted".into())
                .tooltip(tip(title))
                .child(chip(word, Tone::Warn, theme))
        });
        let id = target.id.clone();
        let message = target.summary.clone();
        let parents = details.map_or(&[][..], |details| &details.parent_ids);
        let against = self.details.parent.unwrap_or(1);
        let parents = (parents.len() > 1).then(|| {
            segments("commit-parents", "Merge parent", theme).children(
                parents.iter().enumerate().map(|(at, parent)| {
                    let number = at + 1;
                    segment(
                        row_id("commit-parent", number),
                        format!("Parent {number}"),
                        against == number,
                        theme,
                    )
                    .tooltip(tip(format!(
                        "Diff against Parent {number} ({})",
                        short(parent, 8)
                    )))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.compare_with(number, window, cx);
                    }))
                }),
            )
        });
        let title = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .min_w_0()
            .child(icon(Icon::GitCommit, px(15.), theme.accent))
            .child(
                link("commit-sha", short(&target.id, 8).to_string(), theme)
                    .font_family(CODE_FONT)
                    .tooltip(tip(format!("Click to copy full commit SHA ({id})")))
                    .aria_label("Copy commit SHA")
                    .on_click(cx.listener(move |this, _, _, cx| this.copy_hash(&id, cx))),
            )
            .child(
                div()
                    .id("commit-title")
                    .min_w_0()
                    .truncate()
                    .font_weight(gpui::FontWeight::MEDIUM)
                    .tooltip(tip(message.clone()))
                    .child(message.clone()),
            )
            .children(unlisted)
            .children(mark.map(|mark| suspect_chip(mark, theme)))
            .children(self.render_pull(target, theme, cx))
            .when(!message.is_empty(), |this| {
                this.child(
                    icon_button("commit-copy", Icon::Copy, "Copy commit message", theme).on_click(
                        cx.listener(move |this, _, _, cx| {
                            this.copy_message(&message, cx);
                        }),
                    ),
                )
            })
            .child(div().flex_1())
            .children(parents);
        let email = match (row, details) {
            (Some(row), _) => row.author_email.clone(),
            (None, Some(details)) => details.author_email.clone(),
            _ => String::new(),
        };
        let author = if target.author.is_empty() {
            "—".to_string()
        } else {
            target.author.clone()
        };
        let date = match (details, row) {
            (Some(details), _) if !details.author_date.is_empty() => details.author_date.clone(),
            (_, Some(row)) => format::date_time(row.timestamp),
            _ => "—".into(),
        };
        let running = self.details.load.is_loading() || self.details.signature.is_loading();
        let (signed, good) = words::signature(self.details.signature.value(), running);
        let (shape, ink) = if good {
            (Icon::ShieldCheck, theme.ok)
        } else {
            (Icon::ShieldAlert, theme.muted)
        };
        let signer = self
            .details
            .signature
            .error()
            .map(str::to_string)
            .or_else(|| {
                let check = self.details.signature.value()?;
                let parts = [check.signer.as_str(), check.key.as_str()];
                let said: Vec<_> = parts.into_iter().filter(|part| !part.is_empty()).collect();
                (!said.is_empty()).then(|| said.join(" · "))
            });
        let item = || {
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(5.))
                .text_size(TEXT_META)
                .text_color(theme.muted)
        };
        let facts = div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(10.))
            .child(
                item()
                    .child(disc("commit-author-disc".into(), &target.author, &email))
                    .child(author),
            )
            .child(
                item()
                    .child(icon(Icon::Calendar, px(12.), theme.muted))
                    .child(date),
            )
            .child(
                item()
                    .id("commit-signature")
                    .debug_selector(|| "commit-signature".into())
                    .role(Role::Status)
                    .aria_label(signed)
                    .text_color(ink)
                    .when_some(signer, |this, signer| this.tooltip(tip(signer)))
                    .child(icon(shape, px(12.), ink))
                    .child(signed),
            )
            .children(
                self.tags
                    .iter()
                    .filter(|tag| tag.commit_id == target.id)
                    .map(|tag| self.render_tag(&tag.name, theme, cx)),
            )
            .children(self.render_freshness(theme))
            .child(div().flex_1())
            .children(self.render_actions(target, theme, cx));
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(3.))
            .px(px(10.))
            .py(px(4.))
            .child(title)
            .child(facts)
    }

    fn render_actions(
        &self,
        target: &Target,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let (branch, reset, since) = (target.clone(), target.clone(), target.id.clone());
        vec![
            button("commit-branch", "Branch", Tone::Neutral, theme)
                .tooltip(tip(
                    "Create a branch at this commit — the non-destructive way back to it",
                ))
                .aria_label("Create a branch at this commit")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.act(super::Act::Branch, branch.clone(), window, cx);
                }))
                .into_any_element(),
            button("commit-reset", "Reset", Tone::Neutral, theme)
                .tooltip(tip(
                    "Reset the current branch here (keeps local changes)… — previews which commits would leave the branch first",
                ))
                .aria_label("Reset the current branch to this commit")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.act(super::Act::Reset, reset.clone(), window, cx);
                }))
                .into_any_element(),
            button("commit-suspects", "Suspects since", Tone::Neutral, theme)
                .tooltip(tip(
                    "Find suspects since this commit: treat it as the last known good and rank the commits after it by what the call graph reaches from a symptom",
                ))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.suspects_since(&since, window, cx);
                }))
                .into_any_element(),
        ]
    }

    fn render_pull(
        &self,
        target: &Target,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let found = pull::find(self.pulls.as_ref(), &target.id, &target.summary)?;
        let number = found.number;
        let title = match &found.pr {
            Some(_) => found.line(),
            None => found.unlisted_title(self.pulls.is_some()),
        };
        let checks = found.pr.as_ref().and_then(|pr| {
            (!pr.ci_status.is_empty()).then(|| {
                let (word, tone) = pull::checks(&pr.ci_status);
                chip(word, tone, theme)
            })
        });
        Some(
            button("commit-pull", format!("#{number}"), Tone::Neutral, theme)
                .h(px(20.))
                .tooltip(tip(title))
                .children(checks)
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some(repo) = this.repo.clone() {
                        this.emit_go(Destination::PullRequest { repo, number }, cx);
                    }
                }))
                .into_any_element(),
        )
    }

    fn render_tag(&self, name: &str, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let check = self.details.tags.get(name);
        let value = check.and_then(Load::value);
        let running = check.is_some_and(Load::is_loading);
        let (said, good) = words::signature(value, running);
        let title = match value {
            Some(check) => {
                let signer = if check.signer.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", check.signer)
                };
                let key = if check.key.is_empty() {
                    String::new()
                } else {
                    format!(" · {}", check.key)
                };
                format!("{name}: {said}{signer}{key} — click to re-verify")
            }
            None => format!("Verify signature for tag {name}"),
        };
        let asked = name.to_string();
        let label = if value.is_some() || running {
            format!("{name} {said}")
        } else {
            name.to_string()
        };
        button(
            row_id("commit-tag", name),
            label,
            if good { Tone::Ok } else { Tone::Muted },
            theme,
        )
        .h(px(20.))
        .tooltip(tip(title))
        .on_click(cx.listener(move |this, _, window, cx| {
            this.verify_tag(asked.clone(), window, cx);
        }))
        .into_any_element()
    }

    fn render_freshness(&self, theme: &Theme) -> Vec<AnyElement> {
        let Some(read) = &self.details.provenance else {
            return Vec::new();
        };
        let badge = provenance::badge(read);
        let show = |id: &'static str, label: String, tone: Tone, detail: String| {
            div()
                .id(id)
                .debug_selector(move || id.into())
                .role(Role::Status)
                .aria_label(format!("{label}: {detail}"))
                .tooltip(tip(detail))
                .child(chip(label, tone, theme))
                .into_any_element()
        };
        let mut shown = Vec::new();
        let agent = badge.kind == provenance::Kind::Agent;
        if badge.is_noteworthy() {
            shown.push(show(
                "commit-freshness",
                badge.label,
                badge.tone,
                badge.detail,
            ));
        }
        if !agent {
            if let Some(session) = provenance::session_badge(read) {
                shown.push(show(
                    "commit-session",
                    session.label,
                    Tone::Info,
                    session.detail,
                ));
            }
        }
        shown
    }

    /// Which agent session the commit is tied to, and how that is known.
    fn render_session(&self, theme: &Theme) -> Option<AnyElement> {
        let session = self.details.provenance.as_ref()?.session.as_ref()?;
        let actor = match session.actor_kind.trim() {
            "" => "agent",
            actor => actor,
        };
        let how = provenance::Attribution::of(session.attribution.as_deref()).label();
        let filled = |text: &Option<String>| text.clone().filter(|text| !text.trim().is_empty());
        let part = |id: &'static str, text: String| {
            div()
                .id(id)
                .min_w_0()
                .truncate()
                .tooltip(tip(text.clone()))
                .child(text)
        };
        Some(
            div()
                .id("commit-provenance")
                .debug_selector(|| "commit-provenance".into())
                .role(Role::Group)
                .aria_label("Agent provenance")
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .min_w_0()
                .px(px(12.))
                .py(px(3.))
                .bg(theme.tint(theme.accent))
                .text_size(TEXT_MICRO)
                .text_color(theme.muted)
                .child(chip(actor.to_string(), Tone::Primary, theme))
                .child(
                    div()
                        .flex_none()
                        .font_family(CODE_FONT)
                        .child(session.session_id.clone()),
                )
                .child(how)
                .children(
                    filled(&session.summary).map(|text| part("commit-provenance-summary", text)),
                )
                .children(
                    filled(&session.transcript_path)
                        .map(|text| part("commit-provenance-path", text).font_family(CODE_FONT)),
                )
                .into_any_element(),
        )
    }

    fn render_verdict(&self, commit: &str, theme: &Theme) -> Option<AnyElement> {
        let suspect = &self.suspects.marks.get(commit)?.suspect;
        let names: Vec<&str> = suspect
            .touched
            .iter()
            .map(|touch| touch.qualified_name.as_str())
            .collect();
        let touched = (!names.is_empty()).then(|| {
            let shown = names.len().min(3);
            let rest = if names.len() > shown {
                format!(" +{} more", names.len() - shown)
            } else {
                String::new()
            };
            div()
                .id("commit-verdict-touched")
                .min_w_0()
                .truncate()
                .font_family(CODE_FONT)
                .tooltip(tip(names.join("\n")))
                .child(format!("touched {}{rest}", names[..shown].join(", ")))
        });
        Some(
            div()
                .id("commit-verdict")
                .debug_selector(|| "commit-verdict".into())
                .role(Role::Group)
                .aria_label("Suspect verdict")
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .px(px(12.))
                .py(px(3.))
                .bg(theme.tint(theme.danger))
                .text_size(TEXT_MICRO)
                .text_color(theme.muted)
                .child(super::suspects::evidence(
                    "commit-verdict-evidence",
                    suspect,
                    theme,
                ))
                .child(suspects::hops(suspect.nearest_distance))
                .children(touched)
                .into_any_element(),
        )
    }

    fn render_files(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let pane = div()
            .flex()
            .flex_col()
            .w(relative(1. / 3.))
            .min_w_0()
            .min_h_0()
            .p(px(6.))
            .border_r_1()
            .border_color(theme.border);
        if self.details.load.value().is_none() && self.details.load.error().is_none() {
            return pane
                .child(loading(
                    "commit-loading",
                    "Loading commit details",
                    theme,
                    cx,
                ))
                .into_any_element();
        }
        pane.child(
            list(
                self.details.files.clone(),
                cx.processor(|this, at: usize, window, cx| {
                    let theme = Theme::of(window, cx);
                    match at.checked_sub(1) {
                        None => this.render_about(&theme, cx),
                        Some(at) => this.render_file(at, &theme, cx),
                    }
                }),
            )
            .size_full(),
        )
        .into_any_element()
    }

    /// Everything above the files: totals, message and the model's answers.
    fn render_about(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let details = self.details.load.value();
        let summary = details.map(files::summarize).unwrap_or_default();
        let plus = if summary.partial { "+" } else { "" };
        let view = cx.entity().downgrade();
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pb(px(6.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(TEXT_META)
                    .text_color(theme.muted)
                    .child(match details {
                        Some(_) => format!("Changed files ({})", summary.count),
                        None => "Changed files (--)".into(),
                    })
                    .children(details.map(|details| {
                        div()
                            .flex()
                            .gap(px(4.))
                            .font_family(CODE_FONT)
                            .child(
                                div()
                                    .text_color(theme.ok)
                                    .child(format!("+{}{plus}", details.total_additions)),
                            )
                            .child(
                                div()
                                    .text_color(theme.danger)
                                    .child(format!("-{}{plus}", details.total_deletions)),
                            )
                    })),
            )
            .when_some(self.details.load.error(), |this, problem| {
                this.child(failed(
                    "commit-failed",
                    "Couldn't load commit details",
                    failure::one_line(problem, failure::DETAIL_MAX),
                    button("commit-retry", "Try again", Tone::Neutral, theme)
                        .on_click(cx.listener(|this, _, window, cx| this.read_details(window, cx))),
                    theme,
                ))
            })
            .when(!self.details.body.is_empty(), |this| {
                this.child(markdown::render(
                    "commit-body",
                    &self.details.body,
                    theme,
                    move |address, _, cx| {
                        let address = address.to_string();
                        let _ = view.update(cx, |_, cx| cx.emit(SurfaceEvent::OpenUrl(address)));
                    },
                ))
            })
            .children(
                details
                    .filter(|details| !details.co_authors.is_empty())
                    .map(|details| {
                        caption(
                            format!("Co-authors: {}", details.co_authors.join(", ")),
                            theme,
                        )
                    }),
            )
            .child(self.render_asked(theme, cx))
            .children(summary.note.map(|note| {
                caption(note, theme).when(summary.partial, |this| this.text_color(theme.warn))
            }))
            .into_any_element()
    }

    fn render_file(&self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some((details, file)) = self
            .details
            .load
            .value()
            .and_then(|details| Some((details, details.changed_files.get(at)?)))
        else {
            return div().into_any_element();
        };
        let path = file.path.clone();
        let (folder, name) = path
            .rsplit_once('/')
            .map_or(("", path.as_str()), |(a, b)| (a, b));
        let chosen = self.details.file.as_ref() == Some(&path);
        let restore = |id: &'static str, shape: Icon, label: String, parent: bool| {
            let path = file.path.clone();
            icon_button(row_id(id, at), shape, label, theme)
                .size(px(20.))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.restore_file(path.clone(), parent, window, cx);
                }))
        };
        let can_restore = self.busy.is_none();
        let over = theme.hover;
        let accent = theme.accent;
        let (selection, text, muted) = (theme.selection, theme.text, theme.muted);
        let id = row_id("commit-file", at);
        let pressed = path.clone();
        div()
            .flex()
            .items_center()
            .gap(px(2.))
            .min_w_0()
            .child(
                div()
                    .id(id.clone())
                    .debug_selector(move || id.to_string())
                    .role(Role::Button)
                    .aria_label(format!(
                        "{}, {} added, {} removed",
                        file.path, file.additions, file.deletions
                    ))
                    .aria_selected(chosen)
                    .focusable()
                    .tab_stop(true)
                    .flex()
                    .flex_1()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .h(theme.row_height())
                    .px(px(6.))
                    .rounded(px(6.))
                    .border_1()
                    .border_color(gpui::transparent_black())
                    .cursor_pointer()
                    .focus_visible(move |style| style.border_color(accent))
                    .when(chosen, |this| this.bg(selection))
                    .when(!chosen, |this| this.hover(move |style| style.bg(over)))
                    .tooltip(tip(file.path.clone()))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.show_file(Some(pressed.clone()), window, cx);
                    }))
                    .child(
                        div()
                            .flex_none()
                            .w(px(10.))
                            .font_family(CODE_FONT)
                            .text_size(TEXT_MICRO)
                            .text_color(muted)
                            .child(file.status_code.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .gap(px(5.))
                            .text_size(TEXT_META)
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(text)
                                    .child(name.to_string()),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_color(muted)
                                    .child(folder.to_string()),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .gap(px(4.))
                            .font_family(CODE_FONT)
                            .text_size(TEXT_MICRO)
                            .when(file.additions > 0, |this| {
                                this.child(
                                    div()
                                        .text_color(theme.ok)
                                        .child(format!("+{}", file.additions)),
                                )
                            })
                            .when(file.deletions > 0, |this| {
                                this.child(
                                    div()
                                        .text_color(theme.danger)
                                        .child(format!("-{}", file.deletions)),
                                )
                            }),
                    ),
            )
            .when(can_restore && file.status_code != "D", |this| {
                this.child(restore(
                    "file-restore-at",
                    Icon::RotateCcw,
                    format!("Restore {} at this commit", file.path),
                    false,
                ))
            })
            .when(can_restore && !details.parent_ids.is_empty(), |this| {
                this.child(restore(
                    "file-restore-before",
                    Icon::Undo2,
                    format!("Restore {} before this commit", file.path),
                    true,
                ))
            })
            .into_any_element()
    }

    fn render_diff(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let pane = div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .p(px(8.))
            .gap(px(4.))
            .bg(theme.surface);
        let pane = pane.when_some(self.details.file.clone(), |this, file| {
            this.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_family(CODE_FONT)
                            .text_size(TEXT_META)
                            .child(file),
                    )
                    .child(link("diff-whole", "Show the whole commit", theme).on_click(
                        cx.listener(|this, _, window, cx| this.show_file(None, window, cx)),
                    )),
            )
        });
        if let Some(problem) = self.details.diff.error() {
            return pane
                .child(failed(
                    "diff-failed",
                    "Couldn't read this diff",
                    failure::one_line(problem, failure::DETAIL_MAX),
                    button("diff-retry", "Try again", Tone::Neutral, theme)
                        .on_click(cx.listener(|this, _, window, cx| this.read_diff(window, cx))),
                    theme,
                ))
                .into_any_element();
        }
        let Some(preview) = self.details.diff.value() else {
            return pane
                .child(loading("diff-loading", "Reading the diff…", theme, cx))
                .into_any_element();
        };
        if preview.lines.iter().all(|line| line.is_empty()) {
            let title = if self.details.file.is_some() {
                "No changes in this file"
            } else {
                "No changes in this commit"
            };
            return pane
                .child(empty("diff-empty", title, "", theme))
                .into_any_element();
        }
        let widest = preview.widest;
        let open = preview.cut || preview.short.is_some();
        pane.child(
            uniform_list(
                "commit-diff",
                preview.lines.len(),
                cx.processor(|this, shown: std::ops::Range<usize>, window, cx| {
                    let theme = Theme::of(window, cx);
                    let Some(preview) = this.details.diff.value() else {
                        return Vec::new();
                    };
                    shown
                        .filter_map(|at| {
                            let ink = match preview.kinds.get(at)? {
                                LineKind::Added => theme.ok,
                                LineKind::Removed => theme.danger,
                                LineKind::Hunk => theme.info,
                                LineKind::Header => theme.muted,
                                LineKind::Context => theme.text,
                            };
                            Some(
                                div()
                                    .h(px(17.))
                                    .whitespace_nowrap()
                                    .text_color(ink)
                                    .child(preview.lines.get(at)?.clone()),
                            )
                        })
                        .collect()
                }),
            )
            .track_scroll(&self.details.diff_scroll)
            .with_horizontal_sizing_behavior(ListHorizontalSizingBehavior::Unconstrained)
            .with_width_from_item(Some(widest))
            .flex_1()
            .font_family(CODE_FONT)
            .text_size(TEXT_META),
        )
        .children(
            preview
                .short
                .as_ref()
                .map(|why| caption(format!("Not the whole diff: {why}."), theme)),
        )
        .when(open, |this| {
            let label = if preview.cut {
                format!(
                    "Preview capped at {} lines. Open the full diff",
                    format::grouped(files::PREVIEW_LINES as u64)
                )
            } else {
                "Open the full diff".into()
            };
            this.child(div().flex().child(
                button("diff-open", label, Tone::Neutral, theme).on_click(cx.listener(
                    |this, _, _, cx| {
                        if let Some(repo) = this.repo.clone() {
                            let to = Destination::Diff {
                                repo,
                                commit: this.current.clone(),
                                path: this.details.file.clone(),
                                staged: false,
                            };
                            this.emit_go(to, cx);
                        }
                    },
                )),
            ))
        })
        .into_any_element()
    }

    fn suspects_since(&mut self, commit: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show_list(HistoryList::Suspects, window, cx);
        self.seed_since(commit, window, cx);
    }
}
