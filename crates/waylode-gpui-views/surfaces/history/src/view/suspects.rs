// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which commit broke it: a symptom, and the commits ranked by what they
//! touched near it.

use gpui::{div, prelude::*, px, AnyElement, Context, Entity, Focusable, Role, Window};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, disabled_button, empty, meter, notice, row_id, spinner, tip, toolbar,
    Tone,
};
use waylode_gpui_views::kit::{format, TextField, TextFieldEvent, Theme};

use super::{HistoryView, Marks};
use crate::model::lists::Pinned;
use crate::model::suspects::{
    self as rules, Answer, Query, DEFAULT_DEPTH, DEFAULT_SINCE, MAX_DEPTH,
};
use crate::model::{failure, short, walk};
use crate::wire::{CodeintelSuspect, CodeintelSuspectScope};

/// How many touched symbols a row names.
const TOUCHED: usize = 4;
/// How many refusals or names a tooltip joins.
const JOINED: usize = 12;

pub(super) struct Suspects {
    query: Query,
    /// Kept beside the answer, for the chips of the other lists.
    pub marks: Marks,
    pub symptom: Entity<TextField>,
    since: Entity<TextField>,
    depth: Entity<TextField>,
}

impl Suspects {
    pub fn new(window: &mut Window, cx: &mut Context<HistoryView>) -> Self {
        let symptom = cx.new(|cx| {
            TextField::new("suspects-symptom", "Symptom symbol", cx)
                .placeholder("Symptom: module::function, Class.method, or a file path")
        });
        let since = cx.new(|cx| {
            TextField::new("suspects-since", "Last known good", cx)
                .placeholder(DEFAULT_SINCE)
                .with_text(DEFAULT_SINCE)
        });
        let depth = cx.new(|cx| {
            TextField::new("suspects-depth", "Cone depth", cx).with_text(&DEFAULT_DEPTH.to_string())
        });
        for field in [&symptom, &since, &depth] {
            cx.subscribe_in(field, window, |this, _, event, window, cx| {
                this.take_question(cx);
                if *event == TextFieldEvent::Submitted && !this.suspects.query.loading {
                    this.rank(window, cx);
                }
            })
            .detach();
        }
        Self {
            query: Query::default(),
            marks: Marks::default(),
            symptom,
            since,
            depth,
        }
    }

    pub fn clear(&mut self, cx: &mut Context<HistoryView>) {
        self.query.clear();
        self.marks.clear();
        let fields = [
            (&self.symptom, String::new()),
            (&self.since, DEFAULT_SINCE.to_string()),
            (&self.depth, DEFAULT_DEPTH.to_string()),
        ];
        for (field, text) in fields {
            field.update(cx, |field, cx| field.set_text(&text, cx));
        }
    }
}

impl HistoryView {
    fn take_question(&mut self, cx: &mut Context<Self>) {
        let suspects = &mut self.suspects;
        suspects.query.symptom = suspects.symptom.read(cx).text();
        suspects.query.since = suspects.since.read(cx).text();
        suspects.query.depth = suspects.depth.read(cx).text().trim().parse().ok();
        cx.notify();
    }

    /// Takes a commit as the last good one, and ranks at once when a symptom
    /// is already named.
    pub fn seed_since(&mut self, commit: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.suspects
            .since
            .update(cx, |field, cx| field.set_text(commit, cx));
        self.take_question(cx);
        if self.suspects.query.symptom.trim().is_empty() {
            let focus = self.suspects.symptom.focus_handle(cx);
            window.focus(&focus, cx);
        } else {
            self.rank(window, cx);
        }
    }

    /// Asks about a symbol named elsewhere, such as in the code map.
    pub fn ask_about(&mut self, symptom: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.show_list(crate::model::lists::HistoryList::Suspects, window, cx);
        self.suspects
            .symptom
            .update(cx, |field, cx| field.set_text(symptom, cx));
        self.take_question(cx);
        self.rank(window, cx);
    }

    fn rank(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.repo.is_none() {
            return;
        }
        let Some((question, turn)) = self.suspects.query.start() else {
            return;
        };
        cx.notify();
        let asked = question.clone();
        self.read(
            window,
            cx,
            move |backend, repo| backend.suspects(repo, &asked.symptom, &asked.since, asked.depth),
            move |this, answer, _, cx| {
                let answer = answer
                    .map_err(|problem| failure::failure_line("Couldn't rank suspects", &problem));
                this.suspects.query.finish(turn, &question, answer);
                this.suspects.marks = this.suspects.query.marks();
                cx.notify();
            },
        );
    }

    pub(super) fn render_suspects(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let query = &self.suspects.query;
        let rank = if query.can_run() {
            button("suspects-rank", "Rank suspects", Tone::Primary, theme)
                .on_click(cx.listener(|this, _, window, cx| this.rank(window, cx)))
        } else {
            let why = if query.loading {
                "the walk is running".to_string()
            } else {
                format!("name a symptom, a last good commit and a depth from 1 to {MAX_DEPTH}")
            };
            disabled_button("suspects-rank", "Rank suspects", why, theme)
        };
        let field = |id: &'static str, title: String, field: &Entity<TextField>| {
            div()
                .id(id)
                .min_w_0()
                .tooltip(tip(title))
                .child(field.clone())
        };
        let form = toolbar(theme)
            .child(
                field(
                    "suspects-symptom-box",
                    "The symbol that is misbehaving: module::function, Class.method, or a file path".into(),
                    &self.suspects.symptom,
                )
                .flex_1()
                .min_w(px(220.)),
            )
            .child(
                field(
                    "suspects-since-box",
                    "The last ref the symptom was well at. The window runs from here to the indexed commit, not to HEAD.".into(),
                    &self.suspects.since,
                )
                .w(px(150.)),
            )
            .child(
                field(
                    "suspects-depth-box",
                    format!("How many call edges out from the symptom to walk (1–{MAX_DEPTH})"),
                    &self.suspects.depth,
                )
                .w(px(56.)),
            )
            .child(rank);
        let body = match &query.answer {
            Some(answer) => self.render_answer(answer, theme, cx),
            None if query.loading || query.error.is_some() => div().into_any_element(),
            None => empty(
                "suspects-none",
                "Which commit broke it?",
                "Name the misbehaving symbol and the last ref it was well at in the form above, then rank suspects. The call graph is walked out from the symptom and the lines it reaches are blamed, so the commits here are ranked by what they touched — not by how recent they are. Any commit's details offer “Suspects since”.",
                theme,
            )
            .into_any_element(),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(form)
            .child(
                div()
                    .id("suspects")
                    .debug_selector(|| "suspects".into())
                    .role(Role::Region)
                    .aria_label("Regression suspects")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .gap(px(8.))
                    .p(px(10.))
                    .children(
                        query
                            .error
                            .clone()
                            .map(|problem| notice("suspects-failed", problem, Tone::Danger, theme)),
                    )
                    .when(query.loading, |this| {
                        this.child(
                            div()
                                .id("suspects-loading")
                                .debug_selector(|| "suspects-loading".into())
                                .role(Role::Status)
                                .flex()
                                .items_center()
                                .gap(px(6.))
                                .text_color(theme.muted)
                                .child(spinner("suspects-ring", px(11.), theme, cx))
                                .child("Walking the cone and blaming the lines it reaches…"),
                        )
                    })
                    .child(body),
            )
    }

    fn render_answer(&self, answer: &Answer, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let reason = |text: &Option<String>| {
            text.as_deref()
                .and_then(|text| walk::summarize(&[text], walk::MAX_CHARS))
        };
        let best = rules::best_score(&answer.items);
        div()
            .flex()
            .flex_col()
            .gap(px(8.))
            .children(
                answer
                    .scope
                    .as_ref()
                    .map(|scope| render_scope(scope, theme)),
            )
            .map(|this| {
                if !answer.available {
                    let why =
                        reason(&answer.reason).map_or(String::new(), |why| format!(": {why}"));
                    return this.child(notice(
                        "suspects-unavailable",
                        format!("Suspects unavailable{why} — not the same as no suspects."),
                        Tone::Warn,
                        theme,
                    ));
                }
                if answer.items.is_empty() {
                    return this.child(
                        div()
                            .id("suspects-empty")
                            .debug_selector(|| "suspects-empty".into())
                            .role(Role::Status)
                            .child("Nothing in the cone was touched in this window. The walk ran; it found no commit that reaches the symptom."),
                    );
                }
                this.child(
                    div()
                        .flex()
                        .justify_between()
                        .gap(px(8.))
                        .child(
                            div()
                                .min_w_0()
                                .truncate()
                                .child(format!("Ranked suspects for {}", answer.symptom)),
                        )
                        .child(caption(
                            format!(
                                "{} of {}",
                                answer.items.len(),
                                format::grouped(answer.total as u64)
                            ),
                            theme,
                        )),
                )
                .children(
                    answer
                        .items
                        .iter()
                        .enumerate()
                        .map(|(at, suspect)| self.render_suspect(at + 1, suspect, best, theme, cx)),
                )
                .when(answer.truncated, |this| {
                    this.child(caption(
                        "Suspect list truncated by token budget — commits below the cut are not ruled out.",
                        theme,
                    ))
                })
            })
            .children(reason(&answer.walk_incomplete).map(|why| {
                notice(
                    "suspects-incomplete",
                    format!("Walk incomplete: {why}"),
                    Tone::Warn,
                    theme,
                )
            }))
            .into_any_element()
    }

    fn render_suspect(
        &self,
        rank: usize,
        suspect: &CodeintelSuspect,
        best: u64,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let chosen = self.current.as_ref() == Some(&suspect.commit);
        let commit = suspect.commit.clone();
        let (over, accent) = (theme.hover, theme.accent);
        let id = row_id("suspect-row", rank);
        let when = format::relative_time(suspect.author_time, format::now_seconds());
        let hops = rules::hops(suspect.nearest_distance);
        let touched = suspect.touched.iter().take(TOUCHED).enumerate().map(|(at, touch)| {
            let lines = if touch.lines == 1 { "line" } else { "lines" };
            div()
                .flex()
                .gap(px(8.))
                .text_size(TEXT_MICRO)
                .text_color(theme.muted)
                .child(
                    div()
                        .min_w_0()
                        .truncate()
                        .font_family(CODE_FONT)
                        .text_color(theme.text)
                        .child(touch.qualified_name.clone()),
                )
                .child(div().min_w_0().truncate().child(touch.file_path.clone()))
                .child(
                    div()
                        .flex_none()
                        .child(format!("{} hop · {} {lines}", touch.distance, touch.lines)),
                )
                .child(
                    div()
                        .id(row_id(&format!("suspect-body-{rank}"), at))
                        .flex_none()
                        .tooltip(tip(if touch.body_changed.is_none() {
                            "Whether the body changed couldn't be established — not the same as unchanged."
                        } else {
                            "Whether this commit changed the symbol's body or only moved it."
                        }))
                        .child(rules::body_changed(touch.body_changed)),
                )
        });
        let hidden: Vec<&str> = suspect
            .touched
            .iter()
            .skip(TOUCHED)
            .map(|touch| touch.qualified_name.as_str())
            .collect();
        div()
            .id(id.clone())
            .debug_selector(move || id.to_string())
            .role(Role::Button)
            .aria_label(format!(
                "Suspect {rank}, commit {}, {}, {}, {when}, {hops}",
                short(&suspect.commit, 7),
                rules::evidence_label(&suspect.evidence),
                suspect.author
            ))
            .aria_selected(chosen)
            .focusable()
            .tab_stop(true)
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(4.))
            .p(px(8.))
            .rounded(px(8.))
            .border_1()
            .border_color(if chosen { theme.accent } else { theme.border })
            .cursor_pointer()
            .focus_visible(move |style| style.border_color(accent))
            .when(chosen, |this| this.bg(theme.selection))
            .when(!chosen, |this| this.hover(move |style| style.bg(over)))
            .tooltip(tip("Show this commit in the details below"))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.inspect(
                    Pinned {
                        commit: commit.clone(),
                        label: None,
                        summary: format!("Suspect #{rank}"),
                    },
                    window,
                    cx,
                );
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(format!("#{rank}"))
                    .child(
                        div()
                            .font_family(CODE_FONT)
                            .text_color(theme.accent)
                            .child(short(&suspect.commit, 7).to_string()),
                    )
                    .child(evidence(row_id("suspect-evidence", rank), suspect, theme))
                    .child(div().min_w_0().truncate().child(suspect.author.clone()))
                    .child(caption(
                        format!("{when} · {}", format::date(suspect.author_time)),
                        theme,
                    )),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(div().flex_1().child(meter(
                        row_id("suspect-score", rank),
                        "Score, against the first suspect",
                        rules::share(suspect.score, best),
                        Tone::Danger,
                        theme,
                    )))
                    .child(
                        div()
                            .id(row_id("suspect-hops", rank))
                            .tooltip(tip("Call edges from the symptom to the nearest symbol this commit touched. Zero means it touched the symptom itself."))
                            .child(caption(hops, theme)),
                    ),
            )
            .children(touched)
            .when(!hidden.is_empty(), |this| {
                this.child(
                    div()
                        .id(row_id("suspect-more", rank))
                        .tooltip(tip(joined(&hidden)))
                        .text_size(TEXT_MICRO)
                        .text_color(theme.muted)
                        .child(format!(
                            "+{}",
                            format::plural(hidden.len(), "more symbol", "more symbols")
                        )),
                )
            })
            .into_any_element()
    }
}

/// What ties a commit to the symptom.
pub(super) fn evidence(
    id: impl Into<gpui::SharedString>,
    suspect: &CodeintelSuspect,
    theme: &Theme,
) -> impl IntoElement {
    let tone = rules::evidence_tone(&suspect.evidence);
    div()
        .id(id.into())
        .tooltip(tip(rules::evidence_title(&suspect.evidence)))
        .child(chip(
            rules::evidence_label(&suspect.evidence).to_string(),
            tone,
            theme,
        ))
}

fn joined(names: &[&str]) -> String {
    let shown = names.len().min(JOINED);
    let mut text = names[..shown].join("\n");
    if names.len() > shown {
        text.push_str(&format!("\n+{} more", names.len() - shown));
    }
    text
}

fn render_scope(scope: &CodeintelSuspectScope, theme: &Theme) -> impl IntoElement {
    let known = |text: &str| match text {
        "" => "unknown".to_string(),
        text => text.to_string(),
    };
    let refused = scope.refusals.len();
    let refusals: Vec<&str> = scope.refusals.iter().map(String::as_str).collect();
    div()
        .id("suspects-scope")
        .debug_selector(|| "suspects-scope".into())
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(8.))
        .text_size(TEXT_META)
        .text_color(theme.muted)
        .child(
            div()
                .id("suspects-window")
                .tooltip(tip("The commit the code map was built at. Commits made since it was built are outside this window, because the blamed lines and the graph's offsets have to describe the same content."))
                .child(format!(
                    "Examined {} …back to… {}",
                    known(short(&scope.indexed_head, 7)),
                    known(&scope.since)
                )),
        )
        .child(format!(
            "{} in the cone · {} blamed",
            format::plural(scope.cone_size as usize, "symbol", "symbols"),
            format::grouped(u64::from(scope.blamed_symbols))
        ))
        .child("The window ends at the indexed commit, not at HEAD.")
        .when(refused > 0, |this| {
            this.child(
                div()
                    .id("suspects-refused")
                    .text_color(theme.warn)
                    .tooltip(tip(joined(&refusals)))
                    .child(format!(
                        "{} of the walk refused — the ranking below is a lower bound.",
                        format::plural(refused, "part", "parts")
                    )),
            )
        })
}
