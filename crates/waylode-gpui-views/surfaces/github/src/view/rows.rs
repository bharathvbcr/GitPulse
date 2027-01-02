// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! How the GitHub page is drawn: the header, the list with what is above and
//! below it, and the side column.

use gpui::{
    canvas, div, list, prelude::*, px, AnyElement, Context, Div, SharedString, Stateful, Window,
};
use waylode_gpui_views::kit::format::{now_seconds, parse_rfc3339, relative_time};
use waylode_gpui_views::kit::theme::TEXT_META;
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, disabled_button, disclosure, empty, heading, icon_button, link, loading,
    notice, segment, segments, surface, tip, toggle_chip, toolbar, Tone,
};
use waylode_gpui_views::kit::{Icon, Theme};

use super::desk::{pick, press, retry, select, Seat, Word};
use super::panel::{Checkout, GitHubView, Row, PAGE, WIDE};
use super::parts::{churn, column, fact_chip, line, page_button, panel, section_title};
use super::pull::risk_tone;
use crate::model::actions::{change_page, compare_ref, Change};
use crate::model::facts::{author_name, checks_fact, review_fact, state_fact, Fact};
use crate::model::forge::kind_label;
use crate::model::lists::{
    facet_count, format_hours, pr_head_label, query_needs_github, relative_age, state_heading,
    state_label, summarize_velocity, triage_line, Facet, ME_PRESETS, STATES,
};
use crate::model::text::failure;
use crate::wire::{PrState, PullRequestInfo};

/// `open `, or nothing for every state.
pub(super) fn state_word(state: PrState) -> &'static str {
    match state {
        PrState::Open => "open ",
        PrState::Closed => "closed ",
        PrState::Merged => "merged ",
        PrState::All => "",
    }
}

const FORK: &str = "The head branch is in the contributor's fork, not in this repository";

/// A chip that says more when the mouse is over it.
fn chip_tip(
    id: String,
    label: impl Into<SharedString>,
    tone: Tone,
    more: impl Into<SharedString>,
    theme: &Theme,
) -> Stateful<Div> {
    let name = id.clone();
    chip(label, tone, theme)
        .id(SharedString::from(id))
        .debug_selector(move || name)
        .tooltip(tip(more))
}

fn hours_since(at: &str, now: i64) -> Option<f64> {
    let at = parse_rfc3339(at)?;
    Some((now - at).max(0) as f64 / 3600.)
}

impl GitHubView {
    fn header(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let context = self.context.as_deref();
        let named = context.filter(|c| !c.owner.is_empty()).map(|c| {
            let (name, url) = (format!("{}/{}", c.owner, c.repo), c.html_url.clone());
            if url.is_empty() {
                caption(name, theme).into_any_element()
            } else {
                link("remote-page", name.clone(), theme)
                    .aria_label(format!("Open {name} on GitHub"))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_url(&url, cx)))
                    .into_any_element()
            }
        });
        let remotes = context.map_or(&[][..], |context| &context.remotes);
        let picker = (remotes.len() > 1).then(|| {
            let used = remotes.iter().find(|remote| remote.selected);
            let named = |name: &str, owner: &str, repo: &str| format!("{name}: {owner}/{repo}");
            let shown = used.map_or("Choose a remote".to_string(), |remote| {
                named(&remote.name, &remote.owner, &remote.repo)
            });
            let off = if self.choosing_remote {
                Some("The remote is being switched")
            } else {
                self.loading.then_some("The remote is being read")
            };
            let rows: Vec<(String, String, bool)> = remotes
                .iter()
                .map(|remote| {
                    let label = named(&remote.name, &remote.owner, &remote.repo);
                    (remote.name.clone(), label, remote.selected)
                })
                .collect();
            select(
                "remote-picker",
                "GitHub repository",
                shown,
                off,
                theme,
                cx,
                move |_: &mut Self| {
                    let rows = rows.iter().map(|(name, label, on)| {
                        let name = name.clone();
                        pick(
                            label.clone(),
                            Some(*on),
                            move |this: &mut Self, window, cx| {
                                this.choose_remote(name.clone(), window, cx)
                            },
                        )
                    });
                    rows.collect()
                },
            )
        });
        let fetched = self.fetched_at.map(|at| {
            let ago = relative_time(at, now_seconds());
            caption(format!("fetched {ago}"), theme)
        });
        let compare = self.branch().and_then(|branch| {
            let (remotes, base) = (context?.remotes.as_slice(), self.default_branch());
            let head = compare_ref(&branch, remotes, "origin")?;
            let change = Change::Create {
                base: &base,
                head: Some(&head),
            };
            let url = change_page(&self.repository(), &change)?;
            let name = format!("Open GitHub's new-pull-request form for {branch} onto {base}");
            Some(
                button("remote-compare", "Compare on GitHub", Tone::Neutral, theme)
                    .aria_label(name)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_url(&url, cx))),
            )
        });
        let actions = context.filter(|c| !c.html_url.is_empty()).map(|c| {
            let url = format!("{}/actions", c.html_url);
            button("remote-actions", "Actions", Tone::Neutral, theme)
                .on_click(cx.listener(move |this, _, _, cx| this.open_url(&url, cx)))
        });
        let running = self.local.read(cx).is_running();
        let (ci, ci_off) = if running {
            ("Running…", Some("CI is running locally"))
        } else {
            ("Run CI locally", None)
        };
        let busy = self.loading || self.sections.workflows.read(cx).is_loading();
        toolbar(theme)
            .child(heading("Remote", 1, theme))
            .children(named)
            .children(picker)
            .children(fetched)
            .children(
                self.background_error
                    .clone()
                    .map(|why| notice("remote-background", why, Tone::Warn, theme)),
            )
            .child(div().flex_1())
            .children(compare)
            .children(actions)
            .child(press(
                "remote-ci",
                ci,
                Tone::Neutral,
                ci_off,
                theme,
                cx,
                |this: &mut Self, _, cx| this.local.update(cx, |local, cx| local.run(cx)),
            ))
            .child(
                button("remote-forge", "Forge & Trackers", Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, window, cx| this.open_forge(window, cx))),
            )
            .child(press(
                "remote-refresh",
                if busy { "Refreshing…" } else { "Refresh" },
                Tone::Neutral,
                busy.then_some("GitHub is being read"),
                theme,
                cx,
                |this: &mut Self, window, cx| this.load_all(window, cx),
            ))
    }

    fn item(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = Theme::of(window, cx);
        let (rows, theme) = (self.rows.len(), &theme);
        let body = if at == 0 {
            self.top(theme, cx)
        } else if at <= rows {
            return div()
                .w_full()
                .px(px(12.))
                .pb(px(6.))
                .child(self.row(at - 1, theme, window, cx))
                .into_any_element();
        } else if at == rows + 1 {
            self.foot(theme, cx)
        } else if at == rows + 2 {
            let issues = self.sections.issues.clone();
            column().when(self.shown().is_some(), |this| this.child(issues))
        } else {
            self.side()
        };
        // A row is as wide as its text unless it is told the width of the list.
        body.w_full().px(px(12.)).py(px(6.)).into_any_element()
    }

    fn side(&self) -> Div {
        column().gap(px(16.)).when(self.shown().is_some(), |this| {
            this.child(self.sections.workflows.clone())
                .child(self.firebase.clone())
                .child(self.sections.runs.clone())
                .child(self.sections.releases.clone())
        })
    }

    /// Everything above the pull requests.
    fn top(&mut self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let other = self.forge.clone().filter(|_| !self.is_on_github());
        let other = other.map(|forge| {
            let kind = kind_label(forge.kind);
            let text = format!(
                "Detected {kind} remote {} on {}.",
                forge.full_path, forge.host
            );
            notice("forge-banner", text, Tone::Info, theme).child(
                button(
                    "forge-banner-open",
                    format!("Open {kind} MRs"),
                    Tone::Neutral,
                    theme,
                )
                .on_click(cx.listener(|this, _, window, cx| this.open_forge(window, cx))),
            )
        });
        let out = column()
            .gap(px(10.))
            .children(other)
            .child(self.local.clone())
            .children(
                self.said
                    .clone()
                    .map(|said| notice("remote-said", said, Tone::Ok, theme)),
            )
            .children(
                self.problem
                    .clone()
                    .map(|why| notice("remote-problem", why, Tone::Danger, theme)),
            )
            .children(self.pinned(theme, cx));
        let Some(context) = self.context.clone() else {
            return out.child(loading("remote-loading", "Reading GitHub…", theme, cx));
        };
        if let Some(why) = &context.error {
            let text = format!("Couldn't read the remote. {why}");
            let url = context.html_url.clone();
            let page = (!url.is_empty()).then(|| {
                link("remote-failed-page", url.clone(), theme)
                    .on_click(cx.listener(move |this, _, _, cx| this.open_url(&url, cx)))
            });
            return out
                .child(retry(
                    "remote-failed",
                    text,
                    theme,
                    cx,
                    |this: &mut Self, window, cx| this.load_all(window, cx),
                ))
                .children(page);
        }
        let warnings = context.warnings.iter().enumerate().map(|(at, warning)| {
            notice(
                format!("remote-warning-{at}"),
                warning.clone(),
                Tone::Warn,
                theme,
            )
        });
        let out = out.children(warnings).child(self.list_header(theme, cx));
        if self.in_inbox {
            return out.child(self.inbox.clone());
        }
        let open = self.state == PrState::Open;
        let stale = context.prs_error.as_ref();
        let stale = stale
            .filter(|_| open && !self.loaded().is_empty())
            .map(|why| {
                let at = self.listed_at.map(|at| relative_time(at, now_seconds()));
                let at = at.map_or(String::new(), |at| format!(", {at}"));
                let why = failure("refresh", "the pull requests", why);
                let text = format!("{why} Showing the last list that was read{at}.");
                notice("prs-stale", text, Tone::Warn, theme)
            });
        let queue = open && !context.pull_requests.is_empty();
        out.children(self.create.as_ref().map(|(form, _)| form.clone()))
            .children(stale)
            .when(open && !self.loaded().is_empty(), |this| {
                this.child(self.velocity(theme))
            })
            .when(queue, |this| {
                this.child(self.sections.orchestration.clone())
            })
            .child(self.filters(theme, cx))
            .child(self.presets(theme, cx))
            .children(
                self.search_error
                    .clone()
                    .filter(|_| !self.typed.trim().is_empty())
                    .map(|why| notice("search-failed", why, Tone::Danger, theme)),
            )
            .children(self.search_line(theme))
            .children(self.nothing(theme, cx))
    }

    /// The pull request a link or another page asked for, above the list.
    fn pinned(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let pin = self.pin.as_ref()?;
        let number = self.placement.pin?.number;
        let read = self
            .shown()
            .is_some_and(|context| self.state != PrState::Open || context.prs_error.is_none());
        let apart = read && !self.state_loading && !self.listed_is(number);
        let word = state_word(self.state);
        Some(
            panel(theme)
                .id("pin")
                .debug_selector(|| "pin".into())
                .role(gpui::Role::Region)
                .aria_label(format!("Pull request #{number}"))
                .track_focus(&self.pin_focus)
                .child(
                    line()
                        .child(section_title(format!("Pull request #{number}")))
                        .when(apart, |this| {
                            this.child(caption(
                                format!("Not in the {word}pull requests listed below"),
                                theme,
                            ))
                        })
                        .child(div().flex_1())
                        .child(
                            icon_button(
                                "pin-close",
                                Icon::X,
                                format!("Close pull request #{number}"),
                                theme,
                            )
                            .on_click(
                                cx.listener(|this, _, window, cx| this.close_pin(window, cx)),
                            ),
                        ),
                )
                .child(pin.view.clone()),
        )
    }

    fn list_header(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let inbox = self.in_inbox;
        let title = if inbox {
            "Cross-repository PR inbox"
        } else {
            state_heading(self.state)
        };
        let tab = |id: &'static str, label: &'static str, to: bool, cx: &mut Context<Self>| {
            segment(id, label, inbox == to, theme)
                .on_click(cx.listener(move |this, _, window, cx| this.show_inbox(to, window, cx)))
        };
        let count = (!inbox && self.is_filtered() && self.found().is_none()).then(|| {
            caption(
                format!("{} of {}", self.rows.len(), self.loaded().len()),
                theme,
            )
        });
        let act = if inbox {
            let busy = self.inbox.read(cx).is_loading();
            press(
                "inbox-refresh",
                if busy { "Loading…" } else { "Refresh inbox" },
                Tone::Neutral,
                busy.then_some("The inbox is being read"),
                theme,
                cx,
                |this: &mut Self, _, cx| this.inbox.update(cx, |inbox, cx| inbox.reload(cx)),
            )
        } else {
            button("pr-new", "New pull request", Tone::Neutral, theme)
                .aria_expanded(self.create.is_some())
                .on_click(cx.listener(|this, _, window, cx| this.toggle_create(window, cx)))
        };
        line()
            .child(section_title(title))
            .child(
                segments("pr-views", "Pull request view", theme)
                    .child(tab("view-repo", "Repository", false, cx))
                    .child(tab("view-inbox", "Cross-repository inbox", true, cx)),
            )
            .child(div().flex_1())
            .children(count)
            .child(act)
    }

    fn velocity(&self, theme: &Theme) -> Div {
        let loaded = self.loaded();
        let v = summarize_velocity(loaded, now_seconds());
        let fact = |id: &'static str, text: String, more: String| {
            caption(text, theme).id(id).tooltip(tip(more))
        };
        let part = self.has_next().then(|| {
            let text = match self.total() {
                Some(total) => format!("Based on {} of {total} open PRs", loaded.len()),
                None => format!("Based on {} loaded open PRs", loaded.len()),
            };
            div()
                .id("velocity-part")
                .text_size(TEXT_META)
                .text_color(theme.warn)
                .tooltip(tip("Queue velocity and facet counts cover only the currently loaded pull request slice"))
                .child(text)
        });
        line()
            .gap(px(12.))
            .child(fact(
                "velocity-open",
                format!("median open {}", format_hours(v.median_open_hours)),
                format!("Median time the {} non-draft pull requests in the loaded slice have been open", v.considered),
            ))
            .child(fact(
                "velocity-review",
                format!(
                    "median to first review {}",
                    format_hours(v.median_first_review_hours)
                ),
                "Median time from opening to the first submitted review, across pull requests that have one".into(),
            ))
            .child(fact(
                "velocity-oldest",
                format!("oldest {}", format_hours(v.oldest_open_hours)),
                "Longest-open non-draft pull request in the loaded slice".into(),
            ))
            .children(part)
    }

    fn filters(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let states = STATES.map(|state| {
            let id = format!("pr-state-{}", state_label(state).to_lowercase());
            segment(id, state_label(state), state == self.state, theme).on_click(
                cx.listener(move |this, _, window, cx| this.pick_state(state, window, cx)),
            )
        });
        let mut out =
            line().child(segments("pr-states", "Pull request state", theme).children(states));
        let found = self.found().is_some();
        if self.state == PrState::Open && !self.loaded().is_empty() && !found {
            let facets = Facet::EVERY.map(|facet| {
                let count = facet_count(self.loaded(), facet);
                let id = match facet {
                    Facet::All => "pr-facet-all",
                    Facet::AwaitingReview => "pr-facet-review",
                    Facet::Failing => "pr-facet-failing",
                    Facet::Drafts => "pr-facet-drafts",
                };
                let label = format!("{} {count}", facet.label());
                if facet != Facet::All && count == 0 && self.facet != facet {
                    return disabled_button(id, label, "No loaded pull request is in it", theme);
                }
                segment(id, label, self.facet == facet, theme).on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.facet = facet;
                        this.apply(window, cx);
                    },
                ))
            });
            let sort = |id: &'static str, label: &'static str, to: bool, cx: &mut Context<Self>| {
                segment(id, label, self.by_risk == to, theme).on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.by_risk = to;
                        this.apply(window, cx);
                    },
                ))
            };
            let grouped = self.grouped;
            out = out
                .child(segments("pr-facets", "Pull request filter", theme).children(facets))
                .child(
                    segments("pr-sort", "Sort pull requests", theme)
                        .child(sort("pr-sort-default", "Default", false, cx))
                        .child(sort("pr-sort-risk", "Risk", true, cx)),
                )
                .child(
                    toggle_chip("pr-group", "Group by stack", grouped, theme).on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.grouped = !grouped;
                            this.apply(window, cx);
                        }),
                    ),
                );
        }
        let direct = self.direct().map(|number| {
            button(
                "pr-direct",
                format!("Open PR #{number}"),
                Tone::Primary,
                theme,
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show_pull_request(number, super::DetailTab::Overview, window, cx)
            }))
        });
        let searching = self.searching;
        let search = self.can_search().then(|| {
            press(
                "pr-search",
                if searching {
                    "Searching…"
                } else {
                    "Search GitHub"
                },
                Tone::Neutral,
                searching.then_some("GitHub is being searched"),
                theme,
                cx,
                |this: &mut Self, window, cx| this.search(window, cx),
            )
        });
        let clear = self.is_filtered().then(|| {
            button("pr-clear", "Clear", Tone::Neutral, theme)
                .on_click(cx.listener(|this, _, window, cx| this.clear_filter(window, cx)))
        });
        out.child(div().flex_1().min_w(px(180.)).child(self.query.clone()))
            .children(direct)
            .children(search)
            .children(clear)
    }

    fn presets(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let offered = ME_PRESETS.into_iter();
        let offered = offered.filter(|(_, _, q)| self.is_on_github() || !query_needs_github(q));
        let chips: Vec<_> = offered
            .map(|(id, label, token)| {
                let mut typed = self.typed.split_whitespace();
                let on = typed.any(|part| part.eq_ignore_ascii_case(token));
                toggle_chip(format!("pr-preset-{id}"), label, on, theme).on_click(
                    cx.listener(move |this, _, window, cx| this.toggle_preset(token, window, cx)),
                )
            })
            .collect();
        line().children(chips).child(div().flex_1()).child(caption(
            "j/k move · Enter open · / filter · Esc close",
            theme,
        ))
    }

    fn search_line(&self, theme: &Theme) -> Option<Div> {
        let found = &self.found()?.answer;
        let (count, word) = (found.pull_requests.len(), state_word(self.state));
        if count == 0 {
            return None;
        }
        let text = if found.truncated {
            format!("GitHub found more than {count} {word}pull requests. The first {count} are shown; narrow the search to see others.")
        } else {
            let s = if count == 1 { "" } else { "s" };
            format!("GitHub found {count} {word}pull request{s}.")
        };
        Some(caption(text, theme))
    }

    /// What is said where the rows would be.
    fn nothing(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        if !self.rows.is_empty() {
            return None;
        }
        let (out, word) = (column(), state_word(self.state));
        let clear = |label: &'static str, cx: &mut Context<Self>| {
            line().justify_center().child(
                button("prs-clear", label, Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, window, cx| this.clear_filter(window, cx))),
            )
        };
        if self.found().is_some() {
            let title = format!("No {word}pull request on GitHub matches this search");
            return Some(
                out.child(empty("prs-none", title, "", theme))
                    .child(clear("Clear search", cx)),
            );
        }
        let (loaded, open) = (self.loaded().len(), self.state == PrState::Open);
        if loaded > 0 {
            let mut hint = format!("{loaded} {word}pull requests are loaded.");
            if let Some(number) = self.direct() {
                hint.push_str(&format!(" Open PR #{number} directly to inspect it."));
            } else if self.can_search() {
                hint.push_str(" Search GitHub to look past them.");
            }
            let title = "No pull request matches this filter";
            return Some(
                out.child(empty("prs-none", title, hint, theme))
                    .child(clear("Clear filter", cx)),
            );
        }
        let why = self.shown().and_then(|context| context.prs_error.clone());
        Some(if self.state_loading {
            let what = format!("Reading the {word}pull requests…");
            out.child(loading("prs-loading", what, theme, cx))
        } else if let Some(why) = why.filter(|_| open) {
            let text = format!("Pull request listing unavailable: {why}");
            out.child(notice("prs-failed", text, Tone::Muted, theme))
        } else if let Some(why) = self.page_error.clone() {
            out.child(notice("prs-failed", why, Tone::Danger, theme))
        } else {
            let shown = if self.has_next() { " shown" } else { "" };
            let title = format!("No {word}pull requests{shown}");
            out.child(empty("prs-empty", title, "", theme))
        })
    }

    /// How much of the list this is, and the rest of it.
    fn foot(&self, theme: &Theme, cx: &mut Context<Self>) -> Div {
        let out = column();
        let (loaded, word) = (self.loaded().len(), state_word(self.state));
        if self.in_inbox || self.shown().is_none() || loaded == 0 || self.found().is_some() {
            return out;
        }
        let more = self.has_next() && self.cursor().is_some();
        let off = if self.paging || self.state_loading {
            Some("More pull requests are being read")
        } else {
            self.loading.then_some("GitHub is being read")
        };
        let label = if self.paging {
            "Loading…".to_string()
        } else {
            format!("Load {PAGE} more")
        };
        let count = match self.total() {
            Some(total) => format!("Showing {loaded} of {total} {word}pull requests"),
            None => format!("Showing {loaded} {word}pull requests"),
        };
        out.when(self.has_next() || self.has_extra_pages(), |this| {
            this.child(
                line()
                    .child(caption(count, theme).flex_1())
                    .when(more, |this| {
                        this.child(press(
                            "prs-more",
                            label,
                            Tone::Neutral,
                            off,
                            theme,
                            cx,
                            |this: &mut Self, window, cx| this.load_more(window, cx),
                        ))
                    }),
            )
        })
        .children(
            self.page_error
                .clone()
                .map(|why| notice("prs-page-failed", why, Tone::Danger, theme)),
        )
    }

    fn refs(&self, row: u64, numbers: &[u64], theme: &Theme, cx: &mut Context<Self>) -> Div {
        let links = numbers.iter().map(|number| {
            let number = *number;
            link(
                format!("pr-ref-{row}-{number}"),
                format!("#{number}"),
                theme,
            )
            .aria_label(format!("Show pull request #{number}"))
            .text_size(TEXT_META)
            .on_click(cx.listener(move |_, _, _, cx| cx.emit(Word::Select(number))))
        });
        div().flex().flex_wrap().gap(px(4.)).children(links)
    }

    fn chips(&self, row: &Row, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let pr = &row.pr;
        let number = pr.number;
        let open = self.state == PrState::Open;
        let mut out: Vec<AnyElement> = Vec::new();
        let fact = |fact: &Fact| fact_chip(fact, theme).into_any_element();
        if self.grouped && row.size > 1 {
            let (after, more) = match row.parent {
                Some(parent) => (format!(" · ↳ #{parent}"), format!("Stacked on #{parent}")),
                None => (String::new(), "Stack root pull request".into()),
            };
            let text = format!("stack {}/{}{after}", row.position, row.size);
            let id = format!("pr-stack-{number}");
            out.push(chip_tip(id, text, Tone::Info, more, theme).into_any_element());
        }
        if pr.is_draft {
            out.push(fact(&state_fact(&pr.state, true)));
        }
        if pr.is_cross_repository {
            let id = format!("pr-fork-{number}");
            out.push(chip_tip(id, "fork", Tone::Warn, FORK, theme).into_any_element());
        }
        out.push(fact(&checks_fact(pr)));
        let review = review_fact(&pr.review_decision, &pr.first_review_at, pr.is_draft);
        out.extend(review.map(|review| fact(&review)));
        let labels = pr.labels.iter().take(4);
        out.extend(labels.map(|l| chip(l.clone(), Tone::Neutral, theme).into_any_element()));
        if open {
            let entry = self.risk(pr);
            let risk = entry.map_or("unknown", |entry| &entry.deterministic_risk);
            let more = match entry {
                Some(entry) => triage_line(entry),
                None => "Local diff unavailable; open PR details to inspect.".into(),
            };
            let (id, text) = (format!("pr-risk-{number}"), format!("{risk} risk"));
            out.push(chip_tip(id, text, risk_tone(risk), more, theme).into_any_element());
            if let Some(entry) = entry.filter(|entry| entry.stack_conflict_prs > 0) {
                let (prs, files) = (entry.stack_conflict_prs, entry.stack_conflict_files);
                let id = format!("pr-overlap-{number}");
                let text = format!("{prs} stack overlap");
                let more =
                    format!("Overlaps with {prs} locally fetched PR(s) across {files} file(s)");
                out.push(chip_tip(id, text, Tone::Warn, more, theme).into_any_element());
            }
        }
        let order = self.order_now.as_ref();
        let Some((order, entry)) = order.and_then(|order| {
            let entry = order.order.iter().find(|entry| entry.number == number)?;
            Some((order, entry))
        }) else {
            return out;
        };
        let held = !entry.conflicts_with.is_empty() || entry.in_cycle;
        out.push(
            chip_tip(
                format!("pr-rank-{number}"),
                format!("merge order {}", entry.rank),
                if held { Tone::Warn } else { Tone::Neutral },
                format!(
                    "Recommended position in the merge order: {} of {}",
                    entry.rank,
                    order.order.len()
                ),
                theme,
            )
            .into_any_element(),
        );
        for (text, numbers, tone) in [
            ("after", &entry.depends_on, Tone::Warn),
            ("conflicts with", &entry.conflicts_with, Tone::Danger),
        ] {
            if !numbers.is_empty() {
                let refs = line()
                    .gap(px(3.))
                    .child(chip(text, tone, theme))
                    .child(self.refs(number, numbers, theme, cx));
                out.push(refs.into_any_element());
            }
        }
        if entry.in_cycle {
            out.push(chip("cycle", Tone::Danger, theme).into_any_element());
        }
        out
    }

    fn facts(&self, pr: &PullRequestInfo, theme: &Theme) -> Div {
        let (now, open) = (now_seconds(), self.state == PrState::Open);
        let age = format_hours(hours_since(&pr.created_at, now));
        let mut facts = vec![format!("{} → {}", pr_head_label(pr), pr.base_ref)];
        if !pr.author.is_empty() {
            facts.push(format!("by {}", author_name(&pr.author)));
        }
        facts.push(if open {
            format!("open {age}")
        } else {
            format!("opened {age} ago")
        });
        let updated = relative_age(&pr.updated_at, now);
        if !updated.is_empty() {
            facts.push(format!("updated {updated}"));
        }
        let waited =
            parse_rfc3339(&pr.first_review_at).and_then(|at| hours_since(&pr.created_at, at));
        if waited.is_some() {
            facts.push(format!("first review +{}", format_hours(waited)));
        } else if open && !pr.is_draft {
            facts.push("no review yet".into());
        }
        let files = pr.changed_files.filter(|files| *files > 0);
        line()
            .gap(px(8.))
            .children(facts.into_iter().map(|fact| caption(fact, theme)))
            .children(files.map(|files| {
                let s = if files == 1 { "" } else { "s" };
                let (added, removed) = (pr.additions.unwrap_or(0), pr.deletions.unwrap_or(0));
                line()
                    .gap(px(4.))
                    .child(churn(added, removed, theme))
                    .child(caption(format!("in {files} file{s}"), theme))
            }))
    }

    fn row(
        &mut self,
        at: usize,
        theme: &Theme,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let number = self.rows[at].pr.number;
        let handle = self.focus_of(number, cx);
        let focused = handle.contains_focused(window, cx);
        let row = &self.rows[at];
        let pr = &row.pr;
        let pinned = self.placement.pin.is_some_and(|pin| pin.number == number);
        let open = self.placement.row.is_some_and(|row| row.number == number) && !pinned;
        let locked = self.locked(cx);
        let verb = if open { "Hide" } else { "Show" };
        let checkouts = [
            (
                format!("pr-worktree-{number}"),
                Icon::FolderGit2,
                Checkout::Worktree(number),
                format!("Open pull request #{number} in a new worktree"),
                format!("Opening pull request #{number} in a worktree"),
            ),
            (
                format!("pr-checkout-{number}"),
                Icon::GitBranch,
                Checkout::InPlace(number),
                format!("Checkout pull request #{number} in place"),
                format!("Checking out PR #{number}"),
            ),
        ]
        .map(|(id, icon, what, label, doing)| {
            if self.checkout == Some(what) {
                return disabled_button(id, "…", doing, theme);
            }
            if let Some(why) = locked {
                return disabled_button(id, "…", why, theme);
            }
            icon_button(id, icon, label, theme)
                .on_click(cx.listener(move |this, _, window, cx| this.check_out(what, window, cx)))
        });
        let detail = self.row.as_ref().filter(|_| open);
        let border = if focused { theme.accent } else { theme.border };
        panel(theme)
            .id(SharedString::from(format!("pr-row-{number}")))
            .debug_selector(move || format!("pr-row-{number}"))
            .role(gpui::Role::Group)
            .aria_label(format!("Pull request #{number}"))
            .track_focus(&handle)
            .border_color(border)
            .ml(px(20. * row.depth.min(4) as f32))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(6.))
                    .child(
                        column()
                            .gap(px(3.))
                            .flex_1()
                            .child(
                                line()
                                    .child(
                                        disclosure(
                                            format!("pr-open-{number}"),
                                            format!("#{number} {}", pr.title),
                                            open,
                                            theme,
                                        )
                                        .aria_label(format!(
                                            "{verb} details for pull request #{number}: {}",
                                            pr.title
                                        ))
                                        .on_click(
                                            cx.listener(move |this, _, window, cx| {
                                                this.toggle_row(number, window, cx)
                                            }),
                                        ),
                                    )
                                    .children(self.chips(row, theme, cx)),
                            )
                            .child(self.facts(pr, theme)),
                    )
                    .children(checkouts)
                    .children(page_button(
                        format!("pr-page-{number}"),
                        format!("Open PR #{number} on GitHub"),
                        &pr.url,
                        theme,
                        cx,
                    )),
            )
            .children(detail.map(|opened| opened.view.clone()))
            .into_any_element()
    }
}

impl Render for GitHubView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let (this, wide) = (cx.weak_entity(), self.wide);
        // How much room there is, only a drawn frame knows.
        let measure = canvas(
            move |bounds, _, cx| {
                let now = bounds.size.width >= px(WIDE);
                if now != wide {
                    cx.defer(move |cx| {
                        // An error here means that the view is gone.
                        let _ = this.update(cx, |this, cx| this.set_wide(now, cx));
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();
        let rows = list(
            self.list.clone(),
            cx.processor(|this, at, window, cx| this.item(at, window, cx)),
        );
        let side = (wide && self.shown().is_some()).then(|| {
            self.side()
                .id("remote-side")
                .debug_selector(|| "remote-side".into())
                .w(px(340.))
                .flex_none()
                .overflow_y_scroll()
                .p(px(12.))
                .border_l_1()
                .border_color(theme.border)
        });
        surface("github", "Remote", &theme)
            .track_focus(&self.focus)
            .on_key_down(cx.listener(|this, event, window, cx| this.key(event, window, cx)))
            .relative()
            .child(measure)
            .child(self.header(&theme, cx))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("remote-list")
                            .debug_selector(|| "remote-list".into())
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .child(rows.size_full()),
                    )
                    .children(side),
            )
            .children(self.desk.draw())
            .children(self.modal.as_ref().map(|(modal, _)| modal.clone()))
    }
}
