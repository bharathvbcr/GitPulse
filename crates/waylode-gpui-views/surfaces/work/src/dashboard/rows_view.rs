// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! "Work in flight": one row for each place work is happening, and what
//! narrows them.

use gpui::{div, prelude::*, px, AnyElement, Context, Div, FontWeight, Role};
use waylode_gpui_views::kit::format::{relative_time, short_hash};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_HEAD, TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, card, chip, disclosure, empty, icon_button, link, loading, notice, row_id,
    tip, toggle_chip, Tone,
};
use waylode_gpui_views::kit::{icon, Destination, Icon, SurfaceEvent, Theme};

use super::cards::worktree_segments;
use super::cards_view::segment_bar;
use super::focus::{last_activity, Facet};
use super::here_view::warn_banner;
use super::projection::{RowKind, WorkRow};
use super::view::DashboardView;
use crate::agent_worktree::agent_layout;
use crate::operation::model::{headline, kind_title};
use crate::provenance::freshness_chip;
use crate::text::{count, with_unseen_shown};
use crate::ui::press_area;
use crate::wire::{PolicyStatus, PullRequestInfo, WorkflowRunInfo};

fn status_word(status: PolicyStatus) -> (&'static str, Tone) {
    match status {
        PolicyStatus::Allowed => ("allowed", Tone::Muted),
        PolicyStatus::Demoted => ("demoted", Tone::Warn),
        PolicyStatus::Granted => ("granted", Tone::Info),
        PolicyStatus::Widened => ("widened", Tone::Warn),
        PolicyStatus::Degraded => ("degraded", Tone::Warn),
        PolicyStatus::Warned => ("warned", Tone::Warn),
        PolicyStatus::Blocked => ("blocked", Tone::Danger),
        PolicyStatus::Unchecked => ("unchecked", Tone::Muted),
    }
}

fn ci_fact(status: &str) -> (&'static str, Tone) {
    match status.trim().to_lowercase().as_str() {
        "success" => ("Checks passed", Tone::Ok),
        "failure" => ("Checks failing", Tone::Danger),
        "pending" => ("Checks running", Tone::Warn),
        "none" => ("No checks", Tone::Neutral),
        _ => ("Checks unknown", Tone::Muted),
    }
}

fn review_fact(decision: &str) -> (&'static str, Tone) {
    match decision {
        "APPROVED" => ("Approved", Tone::Ok),
        "CHANGES_REQUESTED" => ("Changes requested", Tone::Danger),
        "REVIEW_REQUIRED" => ("Review required", Tone::Warn),
        _ => ("Review not reported", Tone::Neutral),
    }
}

fn run_state(run: &WorkflowRunInfo) -> &str {
    let (state, unknown) = if run.status.eq_ignore_ascii_case("completed") {
        (&run.conclusion, "conclusion unknown")
    } else {
        (&run.status, "status unknown")
    };
    if state.is_empty() {
        unknown
    } else {
        state
    }
}

impl DashboardView {
    pub(super) fn draw_flight(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let projection = self.projection.as_ref();
        let total = projection.map_or(0, |p| p.rows.len());
        let known = self.worktrees_known();
        let shown = self.visible.len();
        let number = (projection.is_some() && (known || total > 0)).then(|| {
            if shown == total {
                total.to_string()
            } else {
                format!("{shown} / {total}")
            }
        });
        let degraded = projection
            .filter(|p| p.sources.degraded())
            .map(|p| p.sources.summary());
        let toggle = disclosure("work-toggle", "Work in flight", self.work_open, theme)
            .track_focus(&self.work_toggle)
            .on_click(cx.listener(|view, _, _, cx| {
                view.work_open = !view.work_open;
                cx.notify();
            }));
        let blocked = (self.insight.blocked > 0 && !self.work_open).then(|| {
            button("work-show-blocked", "Show blocked", Tone::Warn, theme).on_click(cx.listener(
                |view, _, window, cx| {
                    view.work_open = true;
                    view.set_facet(Facet::Blocked, cx);
                    // The button is gone once the rows are open.
                    window.focus(&view.work_toggle, cx);
                },
            ))
        });
        let bar = projection.map(|p| {
            if known {
                segment_bar("Worktrees", &worktree_segments(&p.rows), theme)
            } else {
                caption("The worktree list couldn't be read.", theme).into_any_element()
            }
        });
        card(theme)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon(Icon::Trees, px(14.), theme.accent))
                    .child(toggle)
                    .children(number.map(|number| chip(number, Tone::Neutral, theme)))
                    .children(degraded.map(|why| {
                        div()
                            .id("work-incomplete")
                            .debug_selector(|| "work-incomplete".into())
                            .tooltip(tip(with_unseen_shown(&why)))
                            .child(chip("Incomplete", Tone::Warn, theme))
                    }))
                    .child(div().flex_1())
                    .children(blocked),
            )
            .children(bar)
            .into_any_element()
    }

    pub(super) fn draw_tiles(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let it = &self.insight;
        let known = self.worktrees_known();
        let Some(sources) = self.projection.as_ref().map(|p| &p.sources) else {
            return div().into_any_element();
        };
        let dash = || "\u{2014}".to_string();
        let number = |known: bool, number: usize| if known { number.to_string() } else { dash() };
        let worktrees = if known {
            let partial = if sources.worktrees.ok {
                ""
            } else {
                "Partial data \u{b7} "
            };
            let unscanned = it.unscanned_dirty;
            let unscanned = if unscanned > 0 {
                format!(" \u{b7} {unscanned} unscanned")
            } else {
                String::new()
            };
            format!("{partial}{} dirty{unscanned}", it.dirty_worktrees)
        } else {
            "Worktree list unavailable".into()
        };
        let agents = if !known {
            "Worktree list unavailable".into()
        } else if it.agent_kinds.is_empty() {
            "No agent worktrees detected".into()
        } else {
            it.agent_kinds.join(", ")
        };
        let blocked = if !known {
            "Operation status unavailable".into()
        } else if it.unscanned_operations > 0 {
            format!("{} not checked", count(it.unscanned_operations, "worktree"))
        } else if it.blocked > 0 {
            "Operations waiting for you".into()
        } else {
            "Parked merges, rebases & picks".into()
        };
        let github = &sources.github;
        let prs = if !github.present {
            "GitHub not available"
        } else if !github.ok {
            "Partial GitHub data"
        } else {
            "Across workspace branches"
        };
        let sure = it.blocked > 0 || (known && it.unscanned_operations == 0);
        let prs_known = github.present && (github.ok || it.pull_requests > 0);
        // A tile that counts nothing is readable and no filter to an empty list.
        let tiles = [
            (
                Facet::All,
                "worktrees",
                Icon::Layers,
                "Worktrees",
                number(known, it.worktrees),
                worktrees,
                true,
            ),
            (
                Facet::Agents,
                "agents",
                Icon::Bot,
                "Agent worktrees",
                number(known, it.agent_worktrees),
                agents,
                it.agent_worktrees > 0,
            ),
            (
                Facet::Blocked,
                "blocked",
                Icon::GitMerge,
                "Blocked",
                number(sure, it.blocked),
                blocked,
                it.blocked > 0,
            ),
            (
                Facet::PullRequests,
                "pulls",
                Icon::GitPullRequest,
                "Pull requests",
                number(prs_known, it.pull_requests),
                prs.into(),
                it.pull_requests > 0,
            ),
        ];
        let tiles = tiles
            .into_iter()
            .map(|(facet, key, shape, label, value, sub, opens)| {
                let on = self.facet == facet;
                let name = format!("{label}: {value}. {sub}");
                let warn = facet == Facet::Blocked && it.blocked > 0;
                let inside = div()
                    .flex()
                    .flex_col()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.))
                            .text_size(TEXT_MICRO)
                            .text_color(theme.muted)
                            .child(icon(shape, px(11.), theme.muted))
                            .child(label),
                    )
                    .child(
                        div()
                            .text_size(TEXT_HEAD)
                            .when(warn, |this| this.text_color(theme.warn))
                            .child(value),
                    )
                    .child(caption(sub, theme).text_size(TEXT_MICRO).truncate());
                let base = if opens {
                    press_area(row_id("work-tile", key), name, theme)
                        .aria_toggled(if on {
                            gpui::Toggled::True
                        } else {
                            gpui::Toggled::False
                        })
                        .on_click(cx.listener(move |view, _, _, cx| {
                            let next = if view.facet == facet {
                                Facet::All
                            } else {
                                facet
                            };
                            view.set_facet(next, cx);
                        }))
                } else {
                    div()
                        .id(row_id("work-tile", key))
                        .aria_label(name)
                        .flex()
                        .border_1()
                };
                base.flex_1()
                    .flex_basis(px(150.))
                    .px(px(12.))
                    .py(px(8.))
                    .rounded(px(12.))
                    .border_color(if on { theme.accent } else { theme.border })
                    .when(on, |this| this.bg(theme.tint(theme.accent)))
                    .child(inside)
            });
        div()
            .flex()
            .flex_wrap()
            .gap(px(10.))
            .children(tiles)
            .into_any_element()
    }

    pub(super) fn draw_filters(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let chips = [
            (Facet::Attention, "attention", "Needs attention", "Parked operations, local changes, unscanned worktrees, failed CI or requested changes"),
            (Facet::Dirty, "dirty", "Uncommitted changes", "Show worktrees with measured uncommitted changes"),
        ];
        let chips = chips.map(|(facet, key, label, why)| {
            toggle_chip(row_id("work-facet", key), label, self.facet == facet, theme)
                .tooltip(tip(why))
                .on_click(cx.listener(move |view, _, _, cx| {
                    let next = if view.facet == facet {
                        Facet::All
                    } else {
                        facet
                    };
                    view.set_facet(next, cx);
                }))
        });
        let total = self.projection.as_ref().map_or(0, |p| p.rows.len());
        let narrowed = self.is_narrowed(cx);
        let clear = button("work-clear", "Clear", Tone::Neutral, theme)
            .on_click(cx.listener(|view, _, _, cx| view.clear_filter(cx)));
        let connect = button("work-connect", "Connect an agent", Tone::Neutral, theme)
            .tooltip(tip("Agents read this same snapshot over MCP 2.0"))
            .on_click(cx.listener(|_, _, _, cx| {
                cx.emit(SurfaceEvent::Go(Destination::Settings {
                    section: Some("agents".into()),
                }));
            }));
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(div().flex_1().min_w(px(210.)).child(self.query.clone()))
            .children(chips)
            .when(narrowed, |this| {
                this.child(caption(format!("{} of {total}", self.visible.len()), theme))
                    .child(clear)
            })
            .child(connect)
            .into_any_element()
    }

    pub(super) fn draw_reading(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        loading(
            "work-reading",
            "Reading the work in this repository\u{2026}",
            theme,
            cx,
        )
        .into_any_element()
    }

    pub(super) fn draw_no_match(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let rows = self.projection.as_ref().map_or(0, |p| p.rows.len());
        let detail = format!("{rows} rows are loaded; the current filter matches none of them.");
        empty("work-no-match", "No row matches this filter", detail, theme)
            .child(
                button("work-no-match-clear", "Clear filter", Tone::Neutral, theme)
                    .on_click(cx.listener(|view, _, _, cx| view.clear_filter(cx))),
            )
            .into_any_element()
    }

    pub(super) fn draw_nothing(&self, theme: &Theme) -> AnyElement {
        let degraded = self
            .projection
            .as_ref()
            .is_some_and(|p| p.sources.degraded());
        if degraded {
            // Not `empty`: what is missing is the answer, not the work.
            let text = "Workspace data unavailable. Some workspace sources couldn't be read. Refresh to try again.";
            return notice("work-unavailable", text, Tone::Warn, theme).into_any_element();
        }
        let detail = "No worktrees, pull requests or runs were found for this repository.";
        empty("work-nothing", "Nothing in flight", detail, theme).into_any_element()
    }

    pub(super) fn draw_row(&self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.projection.as_ref().and_then(|p| p.rows.get(at)) else {
            return div().into_any_element();
        };
        card(theme)
            .id(row_id("work-row", at))
            .debug_selector(move || format!("work-row-{at}"))
            .role(Role::Group)
            .aria_label(self.row_title(row))
            .when(row.operation.is_some(), |this| {
                this.border_color(theme.warn)
            })
            .child(self.draw_row_head(at, row, theme, cx))
            .when(row.kind == RowKind::Worktree, |this| {
                let path = row.paths().next().map(with_unseen_shown);
                this.children(
                    path.map(|path| caption(path, theme).font_family(CODE_FONT).truncate()),
                )
            })
            .child(self.draw_facts(at, row, theme, cx))
            .children(self.draw_row_parked(at, row, theme, cx))
            .children(self.draw_runs(at, row, theme, cx))
            .children(self.draw_checkouts(at, row, theme, cx))
            .children(self.draw_pulls(at, row, theme, cx))
            .into_any_element()
    }

    fn row_title(&self, row: &WorkRow) -> String {
        let tasks = self
            .projection
            .as_ref()
            .is_some_and(|p| p.sources.tasks.present);
        if row.kind == RowKind::Unbound {
            // Without a task store nothing could be bound.
            return if tasks {
                "Not bound to a task"
            } else {
                "Not checked out anywhere"
            }
            .into();
        }
        let names = [row.title.as_str(), &row.task_id, "(untitled)"];
        with_unseen_shown(
            names
                .into_iter()
                .find(|name| !name.is_empty())
                .unwrap_or_default(),
        )
    }

    fn is_here(&self, row: &WorkRow) -> bool {
        row.paths().any(|path| path == self.host.repo)
    }

    fn draw_row_head(
        &self,
        at: usize,
        row: &WorkRow,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let title = self.row_title(row);
        let title = match row.open_path() {
            Some(path) => {
                let path = path.to_string();
                let says = format!("{title}. Open {}", with_unseen_shown(&path));
                press_area(row_id("work-open", at), says, theme)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::MEDIUM)
                            .child(title),
                    )
                    .on_click(cx.listener(move |view, _, _, cx| view.open_checkout(&path, cx)))
                    .into_any_element()
            }
            None => div()
                .min_w_0()
                .truncate()
                .font_weight(FontWeight::MEDIUM)
                .child(title)
                .into_any_element(),
        };
        let agents = row.agent_kinds().into_iter().map(|kind| {
            let slugs = row
                .paths()
                .filter_map(agent_layout)
                .filter(|l| l.kind == kind && !l.slug.is_empty());
            let slugs: Vec<_> = slugs.map(|layout| layout.slug).collect();
            let sessions = if slugs.is_empty() {
                String::new()
            } else {
                format!(" ({})", slugs.join(", "))
            };
            let says = with_unseen_shown(&format!(
                "A worktree {kind} created for a session{sessions}"
            ));
            div()
                .id(format!("work-agent-{at}-{kind}"))
                .tooltip(tip(says))
                .child(chip(with_unseen_shown(&kind), Tone::Primary, theme))
        });
        let lease = row.lease.as_ref().map(|lease| {
            let agent = lease
                .agent
                .as_ref()
                .map(|agent| format!(" ({agent})"))
                .unwrap_or_default();
            let until = lease.expires_at.as_ref().map(|at| format!("expires {at}"));
            let until = until.unwrap_or_else(|| "never expires".into());
            let says = format!("Leased by {}{agent}, {until}", lease.owner);
            div()
                .id(row_id("work-lease", at))
                .tooltip(tip(with_unseen_shown(&says)))
                .child(chip(with_unseen_shown(&lease.status), Tone::Info, theme))
        });
        let task = Some(&row.task_id).filter(|id| !id.is_empty() && **id != row.title);
        let verdicts = row
            .verdicts
            .noteworthy()
            .into_iter()
            .map(|(status, count)| {
                let (word, tone) = status_word(status);
                chip(format!("{word} {count}"), tone, theme)
            });
        // Never counted as allowed: a check that could not be read is no pass.
        let unread = (row.verdicts.unparsed > 0).then(|| {
            div()
                .id(row_id("work-unreadable", at))
                .debug_selector(move || format!("work-unreadable-{at}"))
                .tooltip(tip(
                    "Verdicts this build couldn't read. Not counted as allowed.",
                ))
                .child(chip(
                    format!("unreadable {}", row.verdicts.unparsed),
                    Tone::Danger,
                    theme,
                ))
        });
        // A row of several checkouts shows it at each of them.
        let alone = row
            .worktrees
            .first()
            .filter(|_| row.kind == RowKind::Worktree);
        let checked = alone.and_then(|binding| {
            let record = self.freshness.get(&binding.worktree.head)?;
            freshness_chip(&format!("row-{at}"), record, theme)
        });
        let main = row.worktrees.iter().any(|binding| binding.worktree.is_main);
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .child(title)
            .when(self.is_here(row), |this| {
                this.child(chip("Current worktree", Tone::Primary, theme))
            })
            .children(task.map(|id| caption(with_unseen_shown(id), theme).font_family(CODE_FONT)))
            .children(agents)
            .when(main, |this| {
                this.child(chip("main worktree", Tone::Neutral, theme))
            })
            .children(lease)
            .children(checked)
            .child(div().flex_1())
            .children(verdicts)
            .children(unread)
    }

    fn draw_facts(&self, at: usize, row: &WorkRow, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let Some(sources) = self.projection.as_ref().map(|p| &p.sources) else {
            return div();
        };
        let github = |what: &str, one: &str, number: usize| {
            if !sources.github.ok && number == 0 {
                format!("{what} unknown")
            } else if !sources.github.present {
                format!("{what} unavailable")
            } else {
                count(number, one)
            }
        };
        let dirty = row.dirty();
        let mut facts: Vec<AnyElement> = Vec::new();
        let mut plain = |text: String| facts.push(div().child(text).into_any_element());
        if row.kind != RowKind::Worktree {
            plain(count(row.worktrees.len(), "worktree"));
        }
        plain(github("PRs", "PR", row.pull_requests.len()));
        plain(github("Runs", "run", row.runs.len()));
        if row.grants > 0 {
            plain(count(row.grants, "grant"));
        }
        match row.dirty_count() {
            Some(files) if files > 0 => {
                let changed = row
                    .worktrees
                    .iter()
                    .find(|b| b.worktree.dirty_files.is_some_and(|n| n > 0));
                let path = changed
                    .map(|binding| binding.worktree.path.clone())
                    .unwrap_or_default();
                let preview = link(
                    row_id("work-dirty", at),
                    format!("{files} uncommitted"),
                    theme,
                )
                .text_color(theme.warn)
                .tooltip(tip(format!(
                    "Preview uncommitted files in {}",
                    with_unseen_shown(&path)
                )))
                .on_click(cx.listener(move |view, _, _, cx| view.preview(&path, false, cx)));
                facts.push(preview.into_any_element());
            }
            Some(_) => plain("clean".into()),
            None if row.worktrees.is_empty() => {}
            None if dirty.total == 0 => plain("Bare repository".into()),
            None => plain("Changes not scanned".into()),
        }
        let mut warn = |text: String| {
            facts.push(div().text_color(theme.warn).child(text).into_any_element());
        };
        if row
            .worktrees
            .iter()
            .any(|binding| !binding.operation_checked)
        {
            warn("Operation not checked".into());
        }
        if dirty.scanned < dirty.total && dirty.scanned > 0 {
            warn(format!(
                "{} of {} worktrees scanned",
                dirty.scanned, dirty.total
            ));
        }
        if sources.ledger.present {
            facts.push(
                div()
                    .id(row_id("work-events", at))
                    .tooltip(tip(
                        "Events attributed to this row within the latest 500 recorded events",
                    ))
                    .child(count(row.verdicts.events, "recent event"))
                    .into_any_element(),
            );
        }
        let branches = self.branches.value().map_or(&[][..], Vec::as_slice);
        if let Some(moved) = last_activity(row, branches) {
            let who = if moved.author.is_empty() {
                String::new()
            } else {
                format!(" \u{2014} {}", moved.author)
            };
            facts.push(
                div()
                    .id(row_id("work-moved", at))
                    .tooltip(tip(with_unseen_shown(&format!(
                        "{} last moved{who}",
                        moved.branch
                    ))))
                    .child(relative_time(moved.at, self.clock.now))
                    .into_any_element(),
            );
        }
        div()
            .flex()
            .flex_wrap()
            .items_center()
            .gap_x(px(14.))
            .gap_y(px(3.))
            .text_size(TEXT_META)
            .text_color(theme.muted)
            .children(facts)
    }

    fn draw_row_parked(
        &self,
        at: usize,
        row: &WorkRow,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if let Some(op) = &row.operation {
            let files = op.conflicted_total;
            let left = if files > 0 {
                format!(" \u{2014} {} still conflicted", count(files, "file"))
            } else {
                String::new()
            };
            let text = format!("{}{left}", headline(op));
            let kind = kind_title(op.kind).to_lowercase();
            let label = format!("{text}. Open this worktree to finish or abort the {kind}");
            let path = row.open_path()?.to_string();
            let here = path == self.host.repo;
            return Some(
                warn_banner(row_id("work-parked", at), label, text, theme)
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if here {
                            view.show_conflicts(cx);
                        } else {
                            view.open_checkout(&path, cx);
                        }
                    }))
                    .into_any_element(),
            );
        }
        let files = self.here.conflicted;
        (files > 0 && self.is_here(row)).then(|| {
            let text = format!("{} in this worktree", count(files, "conflicted file"));
            warn_banner(
                row_id("work-conflicted", at),
                format!("{text}. Open the conflict editor"),
                text,
                theme,
            )
            .on_click(cx.listener(|view, _, _, cx| view.show_conflicts(cx)))
            .into_any_element()
        })
    }

    fn draw_runs(
        &self,
        at: usize,
        row: &WorkRow,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        let runs = row.latest_runs();
        let buttons = runs.iter().take(LINKS).map(|run| {
            let stale = row.is_stale_run(run);
            let sha = short_hash(&run.head_sha);
            let name = if run.name.is_empty() { "Workflow" } else { &run.name };
            let old = if stale { format!(" (stale, {sha})") } else { String::new() };
            let label = with_unseen_shown(&format!("{name}: {}{old}", run_state(run)));
            let says = if stale {
                format!("Stale: workflow run {} ran on {sha}, not this worktree's current commit. Open on GitHub", run.id)
            } else {
                format!("Open workflow run {} on GitHub", run.id)
            };
            let url = run.url.clone();
            button(format!("work-run-{at}-{}", run.id), label, Tone::Neutral, theme)
                .tooltip(tip(says))
                .when(stale, |this| this.opacity(0.55))
                .on_click(cx.listener(move |_, _, _, cx| cx.emit(SurfaceEvent::OpenUrl(url.clone()))))
        });
        let buttons: Vec<_> = buttons.collect();
        let rest = cut_note(runs.len(), "workflow runs", theme);
        (!runs.is_empty()).then(|| {
            div()
                .flex()
                .flex_wrap()
                .items_center()
                .gap(px(6.))
                .children(buttons)
                .children(rest)
        })
    }

    /// The worktrees of a row that is not one worktree.
    fn draw_checkouts(
        &self,
        at: usize,
        row: &WorkRow,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if row.kind == RowKind::Worktree || row.worktrees.is_empty() {
            return None;
        }
        let lines = row
            .worktrees
            .iter()
            .take(LINKS)
            .enumerate()
            .map(|(n, binding)| {
                let worktree = &binding.worktree;
                let branch = worktree
                    .branch
                    .as_deref()
                    .map_or("(detached)".into(), with_unseen_shown);
                let (path, dirty_path) = (worktree.path.clone(), worktree.path.clone());
                let says = format!("{branch}. Open {}", with_unseen_shown(&path));
                let files = worktree.dirty_files.filter(|files| *files > 0);
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        press_area(format!("work-checkout-{at}-{n}"), says, theme)
                            .flex_1()
                            .text_size(TEXT_META)
                            .text_color(theme.muted)
                            .child(icon(Icon::GitBranch, px(11.), theme.muted))
                            .child(div().min_w_0().truncate().child(branch))
                            .when(worktree.is_locked, |this| {
                                this.child(chip("locked", Tone::Neutral, theme))
                            })
                            .on_click(
                                cx.listener(move |view, _, _, cx| view.open_checkout(&path, cx)),
                            ),
                    )
                    .children(self.freshness.get(&worktree.head).and_then(|record| {
                        freshness_chip(&format!("checkout-{at}-{n}"), record, theme)
                    }))
                    .children(files.map(|files| {
                        link(
                            format!("work-checkout-dirty-{at}-{n}"),
                            format!("{files} dirty"),
                            theme,
                        )
                        .text_color(theme.warn)
                        .on_click(
                            cx.listener(move |view, _, _, cx| view.preview(&dirty_path, false, cx)),
                        )
                    }))
            });
        let lines: Vec<_> = lines.collect();
        Some(div().flex().flex_col().children(lines).children(cut_note(
            row.worktrees.len(),
            "worktrees",
            theme,
        )))
    }

    fn draw_pulls(
        &self,
        at: usize,
        row: &WorkRow,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if row.pull_requests.is_empty() {
            return None;
        }
        let lines = row.pull_requests.iter().take(LINKS);
        let lines: Vec<_> = lines.map(|pr| self.draw_pull(at, pr, theme, cx)).collect();
        Some(
            div()
                .flex()
                .flex_col()
                .gap(px(2.))
                .children(lines)
                .children(cut_note(row.pull_requests.len(), "pull requests", theme)),
        )
    }

    fn draw_pull(
        &self,
        at: usize,
        pr: &PullRequestInfo,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Div {
        let (number, url) = (pr.number, pr.url.clone());
        let label = with_unseen_shown(&format!("#{number} {}", pr.title));
        let (checks, checks_tone) = ci_fact(&pr.ci_status);
        let (review, review_tone) = review_fact(&pr.review_decision);
        div()
            .flex()
            .items_center()
            .gap(px(6.))
            .text_size(TEXT_META)
            .child(icon(Icon::GitPullRequest, px(11.), theme.accent))
            .child(
                press_area(format!("work-pr-{at}-{number}"), label.clone(), theme)
                    .flex_1()
                    .child(div().min_w_0().truncate().child(label))
                    .on_click(cx.listener(move |view, _, _, cx| {
                        let repo = view.host.repo.clone().into();
                        cx.emit(SurfaceEvent::Go(Destination::PullRequest { repo, number }));
                    })),
            )
            .when(pr.is_draft, |this| {
                this.child(chip("Draft", Tone::Neutral, theme))
            })
            .child(chip(checks, checks_tone, theme))
            .child(chip(review, review_tone, theme))
            .child(
                icon_button(
                    format!("work-pr-web-{at}-{number}"),
                    Icon::ExternalLink,
                    format!("Open PR #{number} on GitHub"),
                    theme,
                )
                .on_click(
                    cx.listener(move |_, _, _, cx| cx.emit(SurfaceEvent::OpenUrl(url.clone()))),
                ),
            )
    }
}

/// The most things of one kind that one row writes out: it is drawn as a whole.
const LINKS: usize = 50;

fn cut_note(all: usize, noun: &str, theme: &Theme) -> Option<Div> {
    (all > LINKS).then(|| caption(format!("Showing {LINKS} of {all} {noun}."), theme))
}
