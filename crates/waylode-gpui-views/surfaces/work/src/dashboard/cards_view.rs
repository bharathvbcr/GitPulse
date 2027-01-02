// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The cards, ported from `components/dashboard/*.svelte`. Each is its own
//! source, so one that failed leaves the others standing. What is not known is
//! a dash, never a zero.

use gpui::{
    div, prelude::*, px, relative, AnyElement, App, ClickEvent, Context, Hsla, Role, Window,
};
use waylode_gpui_views::kit::format::{grouped, relative_time};
use waylode_gpui_views::kit::theme::{TEXT_DISPLAY, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, card, chip, dot, heading, loading, notice, row_id, tip, Tone,
};
use waylode_gpui_views::kit::{icon, Destination, Icon, SurfaceEvent, Theme};

use super::cards::{
    age_segments, agent_segments, assigned_to, assignee_text, live_shortfall, owned_by, pr_detail,
    pr_segments, priority_label, relative_due, seconds, segment_summary, tasks_due, AgentDoor,
    AgentState, Deadlines, Fill, PrBucket, Segment, Urgency, OPEN,
};
use super::load::GlanceList;
use super::view::{CardId, DashboardView};
use crate::text::{clause, head, with_unseen_shown};
use crate::ui::press_area;
use crate::wire::BranchInfo;

/// Rows before "Show all", and the most an opened card draws. The number over
/// them still counts all.
const PREVIEW: usize = 5;
const EXPANDED: usize = 100;

pub(super) fn fill_ink(fill: Fill, theme: &Theme) -> Hsla {
    match fill {
        Fill::Danger => theme.danger,
        Fill::Warn => theme.warn,
        Fill::Ok => theme.ok,
        Fill::Info => theme.info,
        Fill::Neutral => theme.muted,
        Fill::Unknown => theme.muted.opacity(0.45),
        Fill::Step(step) => theme.accent.opacity(0.25 * f32::from(step.clamp(1, 4))),
    }
}

/// One strip in proportion, and its legend with every number, so that nothing is
/// told by colour or length alone.
pub(super) fn segment_bar(label: &str, segments: &[Segment], theme: &Theme) -> AnyElement {
    let shown: Vec<_> = segments
        .iter()
        .filter(|segment| segment.count > 0)
        .collect();
    let strip = shown.iter().map(|segment| {
        let mut part = div()
            .h_full()
            .min_w(px(4.))
            .rounded(px(2.))
            .bg(fill_ink(segment.fill, theme));
        part.style().flex_grow = Some(segment.count as f32);
        part
    });
    let legend = shown.iter().map(|segment| {
        div()
            .flex()
            .items_center()
            .gap(px(5.))
            .child(dot(fill_ink(segment.fill, theme)))
            .child(segment.label)
            .child(
                div()
                    .text_color(theme.text)
                    .child(grouped(segment.count as u64)),
            )
    });
    div()
        .flex()
        .flex_col()
        .gap(px(6.))
        .child(
            div()
                .id(row_id("bar", label))
                .role(Role::Image)
                .aria_label(format!("{label}: {}", segment_summary(segments)))
                .flex()
                .gap(px(2.))
                .h(px(8.))
                .w_full()
                .overflow_hidden()
                .rounded_full()
                .when(shown.is_empty(), |this| this.bg(theme.border))
                .children(strip),
        )
        .child(
            div()
                .flex()
                .flex_wrap()
                .gap_x(px(12.))
                .gap_y(px(4.))
                .text_size(TEXT_MICRO)
                .text_color(theme.muted)
                .children(legend),
        )
        .into_any_element()
}

/// One line of a card: a mark, a name, a quieter second line, facts at the right.
struct Line {
    title: String,
    primary: String,
    secondary: String,
    lead: Option<AnyElement>,
    facts: Vec<AnyElement>,
    opens: SurfaceEvent,
}

/// What one card shows.
struct Card {
    id: CardId,
    title: &'static str,
    icon: Icon,
    /// `None` when it is not known.
    count: Option<usize>,
    at_least: bool,
    caption: String,
    noun: &'static str,
    empty: &'static str,
    /// The first read still runs.
    pending: bool,
    notice: Option<String>,
    door: (&'static str, Destination),
    visual: Vec<AnyElement>,
    /// Of the list behind the card, `None` when it is not known.
    len: Option<usize>,
    lines: Vec<Line>,
}

fn joined(parts: &[&str]) -> String {
    let parts: Vec<_> = parts
        .iter()
        .filter(|part| !part.is_empty())
        .copied()
        .collect();
    parts.join(" \u{b7} ")
}

fn when(count: usize, text: String) -> String {
    if count > 0 {
        text
    } else {
        String::new()
    }
}

impl DashboardView {
    pub(super) fn draw_card(
        &self,
        id: CardId,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let limit = if self.expanded.contains(&id) {
            EXPANDED
        } else {
            PREVIEW
        };
        let card = match id {
            CardId::PullRequests => self.pull_requests(limit, theme),
            CardId::Issues => self.issues(limit, theme),
            CardId::Tasks => self.tasks_card(limit, theme),
            CardId::Agents => self.agents_card(limit, theme),
            CardId::LocalBranches => self.branches_card(false, limit, theme),
            CardId::RemoteBranches => self.branches_card(true, limit, theme),
        };
        self.draw(card, theme, cx)
    }

    fn draw(&self, it: Card, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let key = it.id.key();
        let (door, target) = it.door;
        let door =
            button(row_id("card-door", key), door, Tone::Neutral, theme).on_click(go(target, cx));
        let number = match it.count {
            None => "\u{2014}".to_string(),
            Some(count) => format!(
                "{}{}",
                grouped(count as u64),
                if it.at_least { "+" } else { "" }
            ),
        };
        let note = it.notice.map(|text| {
            let note = notice(row_id("card-notice", key), text, Tone::Muted, theme);
            note.when(it.id == CardId::Tasks, |this| {
                let again = button("tasks-retry", "Try again", Tone::Neutral, theme);
                this.child(
                    again.on_click(cx.listener(|view, _, window, cx| view.read_tasks(window, cx))),
                )
            })
        });
        let expanded = self.expanded.contains(&it.id);
        let rows = it
            .lines
            .into_iter()
            .enumerate()
            .map(|(at, line)| draw_line(key, at, line, theme, cx));
        let rows: Vec<_> = rows.collect();
        let len = it.len.unwrap_or(0);
        let all = it.count.unwrap_or(0).max(len);
        let id = it.id;
        card(theme)
            .id(row_id("card", key))
            .debug_selector(move || format!("card-{key}"))
            .role(Role::Group)
            .aria_label(it.title)
            .flex_grow(1.)
            .flex_basis(px(300.))
            .gap(px(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(icon(it.icon, px(14.), theme.accent))
                    .child(heading(it.title, 3, theme).flex_1().min_w_0().truncate())
                    .child(door),
            )
            .child(
                div()
                    .id(row_id("card-count", key))
                    .debug_selector(move || format!("card-count-{key}"))
                    .aria_label(format!("{number} {}", it.caption))
                    .flex()
                    .items_baseline()
                    .gap(px(8.))
                    .child(div().flex_none().text_size(TEXT_DISPLAY).child(number))
                    .child(caption(it.caption, theme).min_w_0().truncate()),
            )
            .children(note)
            .when(it.pending, |this| {
                this.child(loading(
                    row_id("card-loading", key),
                    "Reading\u{2026}",
                    theme,
                    cx,
                ))
            })
            .children(it.visual)
            .when(it.len == Some(0), |this| {
                this.child(caption(it.empty, theme))
            })
            .when(len > 0, |this| {
                this.child(
                    div()
                        .id(row_id("card-rows", key))
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .when(expanded, |this| this.max_h(px(320.)).overflow_y_scroll())
                        .children(rows),
                )
            })
            .when(expanded && len > EXPANDED, |this| {
                let first = format!(
                    "The first {EXPANDED} of {} are listed here.",
                    grouped(all as u64)
                );
                this.child(caption(first, theme))
            })
            .when(len > PREVIEW, |this| {
                let label = if expanded {
                    "Show fewer".to_string()
                } else {
                    format!("Show all {} {}", len.min(EXPANDED), it.noun)
                };
                let more = button(row_id("card-more", key), label, Tone::Neutral, theme);
                this.child(
                    div()
                        .flex()
                        .child(more.on_click(cx.listener(move |view, _, _, cx| {
                            if !view.expanded.remove(&id) {
                                view.expanded.insert(id);
                            }
                            cx.notify();
                        }))),
                )
            })
            .into_any_element()
    }

    /// Why one of GitHub's lists is missing or old.
    fn github_failure<T>(&self, what: &str, list: &GlanceList<T>) -> Option<String> {
        let error = list
            .error
            .as_ref()?
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let shown = list.at.map(|at| {
            format!(
                " Showing the list from {}.",
                relative_time(at, self.clock.now)
            )
        });
        let error = with_unseen_shown(clause(&head(&error, 160)));
        Some(format!(
            "Couldn't read {what}. {error}.{}",
            shown.unwrap_or_default()
        ))
    }

    fn yours<'a>(&self, lists: impl Iterator<Item = &'a Vec<String>>, more: &str) -> String {
        let viewer = self.glance.viewer.as_deref();
        let count = lists.filter(|names| assigned_to(names, viewer)).count();
        when(count, format!("{count}{more} assigned to you"))
    }

    fn ago(&self, at: i64) -> AnyElement {
        div()
            .child(relative_time(at, self.clock.now))
            .into_any_element()
    }

    fn pull_requests(&self, limit: usize, theme: &Theme) -> Card {
        let list = &self.glance.pull_requests;
        let prs = self.ranked.pull_requests.as_deref();
        let all = prs.unwrap_or_default();
        let more = if list.truncated { "+" } else { "" };
        let of = |wanted: &[PrBucket]| {
            all.iter()
                .filter(|pr| wanted.contains(&PrBucket::of(pr)))
                .count()
        };
        let (urgent, ready) = (
            of(&[PrBucket::Failing, PrBucket::Changes]),
            of(&[PrBucket::Ready]),
        );
        let yours = self.yours(all.iter().map(|pr| &pr.assignees), more);
        let fix = when(urgent, format!("{urgent}{more} to fix"));
        let merge = when(ready, format!("{ready}{more} ready to merge"));
        let viewer = self.glance.viewer.as_deref();
        let line = |pr: &crate::wire::PullRequestInfo| {
            let bucket = PrBucket::of(pr);
            let title = with_unseen_shown(&pr.title);
            Line {
                title: format!("{}. Open #{} {title} on GitHub", bucket.label(), pr.number),
                primary: title,
                secondary: joined(&[
                    &format!("#{}", pr.number),
                    &pr_detail(pr),
                    &assignee_text(&pr.assignees, viewer),
                ]),
                lead: Some(dot(fill_ink(bucket.fill(), theme)).into_any_element()),
                facts: vec![self.ago(seconds(&pr.updated_at))],
                opens: SurfaceEvent::OpenUrl(pr.url.clone()),
            }
        };
        let none = self.glance.no_remote;
        Card {
            id: CardId::PullRequests,
            title: "Pull requests",
            icon: Icon::GitPullRequest,
            count: prs.filter(|_| !none).map(<[_]>::len),
            at_least: list.truncated,
            caption: if none {
                "no GitHub remote".into()
            } else {
                joined(&["open", &yours, &fix, &merge])
            },
            noun: "pull requests",
            empty: if none {
                NO_REMOTE
            } else {
                "No open pull requests."
            },
            pending: prs.is_none() && self.is_loading(),
            notice: self.github_failure("pull requests", list),
            door: ("Remote", REMOTE),
            visual: bar("Pull requests", all.is_empty(), pr_segments(all), theme),
            len: prs.map(<[_]>::len),
            lines: all.iter().take(limit).map(line).collect(),
        }
    }

    fn issues(&self, limit: usize, theme: &Theme) -> Card {
        let list = &self.glance.issues;
        let issues = self.ranked.issues.as_deref();
        let all = issues.unwrap_or_default();
        let more = if list.truncated { "+" } else { "" };
        let week = self.clock.now - 7 * 86_400;
        let moved = all
            .iter()
            .filter(|issue| seconds(&issue.updated_at) >= week)
            .count();
        let moved = when(moved, format!("{moved}{more} updated this week"));
        let yours = self.yours(all.iter().map(|issue| &issue.assignees), more);
        let viewer = self.glance.viewer.as_deref();
        let line = |issue: &crate::wire::IssueInfo| {
            let title = with_unseen_shown(&issue.title);
            let labels = issue
                .labels
                .iter()
                .take(2)
                .cloned()
                .collect::<Vec<_>>()
                .join(", ");
            Line {
                title: format!("Open #{} {title} on GitHub", issue.number),
                primary: title,
                secondary: with_unseen_shown(&joined(&[
                    &format!("#{}", issue.number),
                    &issue.author,
                    &assignee_text(&issue.assignees, viewer),
                    &labels,
                ])),
                lead: Some(icon(Icon::CircleDot, px(12.), theme.ok).into_any_element()),
                facts: vec![self.ago(seconds(&issue.updated_at))],
                opens: SurfaceEvent::OpenUrl(issue.url.clone()),
            }
        };
        let none = self.glance.no_remote;
        let ages = age_segments(
            all.iter().map(|issue| seconds(&issue.updated_at)),
            self.clock.now,
        );
        Card {
            id: CardId::Issues,
            title: "Issues",
            icon: Icon::CircleDot,
            count: issues.filter(|_| !none).map(<[_]>::len),
            at_least: list.truncated,
            caption: if none {
                "no GitHub remote".into()
            } else {
                joined(&["open", &yours, &moved])
            },
            noun: "issues",
            empty: if none { NO_REMOTE } else { "No open issues." },
            pending: issues.is_none() && self.is_loading(),
            notice: self.github_failure("issues", list),
            door: ("Remote", REMOTE),
            visual: bar("Issues by last update", all.is_empty(), ages, theme),
            len: issues.map(<[_]>::len),
            lines: all.iter().take(limit).map(line).collect(),
        }
    }

    fn tasks_card(&self, limit: usize, theme: &Theme) -> Card {
        // An answer that could not name the repository is no answer.
        let read = self.tasks.value().filter(|read| !read.unplaced);
        let unplaced = self.tasks.value().is_some_and(|read| read.unplaced) && !self.is_loading();
        let notice = self.tasks.error().map(str::to_string).or_else(|| {
            unplaced.then(|| "Couldn't tell which repository this checkout belongs to, so its tasks are not shown.".into())
        });
        let all = if read.is_some() {
            self.ranked.tasks.as_slice()
        } else {
            &[]
        };
        let partial = read.is_some_and(|read| read.open.truncated);
        let more = if partial { "+" } else { "" };
        let me = read.and_then(|read| read.identity.as_ref());
        let is_mine = |task: &crate::wire::TaskCard| owned_by(task.owner.as_deref(), me);
        let mine = all.iter().filter(|task| is_mine(task)).count();
        let deadlines = Deadlines::of(all, &self.clock);
        let overdue = when(
            deadlines.overdue,
            format!("{}{more} overdue", deadlines.overdue),
        );
        let yours = when(mine, format!("{mine}{more} assigned to you"));
        let line = |task: &crate::wire::TaskCard| {
            let title = with_unseen_shown(&task.title);
            let owner = match &task.owner {
                _ if is_mine(task) => "assigned to you".into(),
                Some(owner) if !owner.is_empty() => {
                    format!("assigned to {}", with_unseen_shown(owner))
                }
                _ => "unassigned".into(),
            };
            let due = relative_due(task, &self.clock).map(|(text, urgency)| {
                let (word, tone) = match urgency {
                    Urgency::Overdue => ("Overdue", Tone::Danger),
                    Urgency::Soon => ("Due", Tone::Warn),
                    Urgency::Later => ("Due", Tone::Neutral),
                };
                chip(format!("{word} {text}"), tone, theme).into_any_element()
            });
            let at = task
                .due_at
                .filter(|at| *at > 0)
                .map(|at| format!(", due {}", self.clock.date_time(at)));
            Line {
                title: format!("Open {title}{}", at.unwrap_or_default()),
                primary: title,
                secondary: joined(&[task.status.label(), priority_label(task.priority), &owner]),
                lead: None,
                facts: due.into_iter().collect(),
                opens: SurfaceEvent::Go(Destination::Task {
                    id: task.id.clone(),
                }),
            }
        };
        let mut visual = Vec::new();
        if !all.is_empty() {
            let counts = read.map(|read| read.open.counts).unwrap_or_default();
            let steps = OPEN
                .iter()
                .zip(counts)
                .enumerate()
                .map(|(at, (status, count))| Segment {
                    label: status.label(),
                    count,
                    fill: Fill::Step(4 - at as u8),
                });
            visual.push(segment_bar(
                "Tasks by status",
                &steps.collect::<Vec<_>>(),
                theme,
            ));
            visual.push(draw_deadlines(&deadlines, all.len(), partial, theme));
        }
        Card {
            id: CardId::Tasks,
            title: "Tasks and deadlines",
            icon: Icon::ListChecks,
            count: read.map(|read| read.open.counts.iter().sum()),
            at_least: false,
            caption: joined(&["open", &overdue, &yours]),
            noun: "tasks",
            empty: "No open tasks for this repository.",
            pending: read.is_none() && notice.is_none(),
            notice,
            door: (
                "Board",
                Destination::View {
                    view: "work",
                    section: Some("tasks"),
                },
            ),
            visual,
            len: read.map(|_| all.len()),
            lines: all.iter().take(limit).map(line).collect(),
        }
    }

    fn agents_card(&self, limit: usize, theme: &Theme) -> Card {
        let now = self.agents.value();
        let entries = self.ranked.agents.as_slice();
        let failed = self
            .agents
            .error()
            .map(|why| format!("Couldn't read the agents. {}.", clause(why)));
        let unread = failed.or_else(|| now.and_then(|now| now.unread.clone()));
        let shortfall = live_shortfall(now.and_then(|now| now.live.as_ref()));
        let scanning = now.is_none_or(|now| now.scanning) && self.agents.error().is_none();
        let partial = now.is_none() || unread.is_some() || shortfall.is_some();
        // Nothing seen by a read that did not finish is unknown, not none.
        let known = !partial || !entries.is_empty();
        let needs = entries
            .iter()
            .filter(|entry| entry.state == AgentState::Needs)
            .count();
        let caption = if needs > 0 {
            format!("at work \u{b7} {needs} waiting for you")
        } else if now.is_none() && scanning {
            "reading agents".into()
        } else if unread.is_some() {
            "not fully read".into()
        } else {
            "at work".into()
        };
        let tone = |state| match state {
            AgentState::Needs => Tone::Warn,
            AgentState::Running => Tone::Ok,
            AgentState::Idle => Tone::Neutral,
            AgentState::Outside => Tone::Info,
        };
        let line = |entry: &super::cards::AgentEntry| {
            let mut facts: Vec<_> = entry.at.map(|at| self.ago(at)).into_iter().collect();
            facts.push(
                chip(with_unseen_shown(&entry.word), tone(entry.state), theme).into_any_element(),
            );
            let name = with_unseen_shown(&entry.name);
            Line {
                title: format!("Open {name}"),
                primary: name,
                secondary: with_unseen_shown(&entry.detail),
                lead: Some(icon(Icon::Bot, px(13.), theme.muted).into_any_element()),
                facts,
                opens: SurfaceEvent::Go(match &entry.door {
                    AgentDoor::Terminal(id) => Destination::Terminal { id: id.clone() },
                    AgentDoor::Thread(id) => Destination::Thread { id: id.clone() },
                    AgentDoor::Agents => Destination::Agents,
                }),
            }
        };
        let mut visual = bar(
            "Agents by state",
            entries.is_empty(),
            agent_segments(entries),
            theme,
        );
        let read_at = now
            .filter(|now| now.live.is_some() && known)
            .and_then(|now| now.read_at);
        visual.extend(read_at.map(|at| {
            let at = relative_time(at, self.clock.now.max(at));
            caption_line(format!("Started outside Waylode: read {at}"), theme)
        }));
        Card {
            id: CardId::Agents,
            title: "Agents now",
            icon: Icon::Bot,
            count: known.then_some(entries.len()),
            at_least: partial && !entries.is_empty(),
            caption,
            noun: "agents",
            empty: "No agent is running here.",
            pending: !known && scanning,
            notice: if scanning { None } else { unread.or(shortfall) },
            door: ("Agents", Destination::Agents),
            visual,
            len: known.then_some(entries.len()),
            lines: entries.iter().take(limit).map(line).collect(),
        }
    }

    fn branches_card(&self, remote: bool, limit: usize, theme: &Theme) -> Card {
        let rows = if remote {
            &self.ranked.remote
        } else {
            &self.ranked.local
        };
        let known = self.branches.value().is_some();
        let gone = rows.iter().filter(|branch| branch.is_gone).count();
        let mut remotes: Vec<_> = rows
            .iter()
            .filter_map(|branch| branch.remote_name.as_deref())
            .collect();
        remotes.sort_unstable();
        remotes.dedup();
        let caption = match (remote, remotes.as_slice()) {
            (false, _) if gone > 0 => {
                format!("in this repository \u{b7} {gone} with a deleted upstream")
            }
            (false, _) => "in this repository".into(),
            (true, [one]) => format!("on {}", with_unseen_shown(one)),
            (true, []) => "on remotes".into(),
            (true, many) => format!("on {} remotes", many.len()),
        };
        let what = if remote {
            "Remote branches by last commit"
        } else {
            "Local branches by last commit"
        };
        let ages = age_segments(
            rows.iter().map(|branch| branch.last_commit_timestamp),
            self.clock.now,
        );
        let failed = self.branches.error().map(|why| {
            let why = clause(why);
            let old = if known {
                " The list is from an earlier read."
            } else {
                ""
            };
            format!("Couldn't read this repository's branches. {why}.{old}")
        });
        Card {
            id: if remote {
                CardId::RemoteBranches
            } else {
                CardId::LocalBranches
            },
            title: if remote {
                "Remote branches"
            } else {
                "Local branches"
            },
            icon: if remote { Icon::Cloud } else { Icon::GitBranch },
            count: known.then_some(rows.len()),
            at_least: false,
            caption,
            noun: "branches",
            empty: if remote {
                "No remote branches. Fetch a remote to see its branches."
            } else {
                "No local branches yet."
            },
            pending: !known && failed.is_none(),
            notice: failed,
            door: (
                "Graph",
                Destination::View {
                    view: "history",
                    section: Some("graph"),
                },
            ),
            visual: bar(what, rows.is_empty(), ages, theme),
            len: known.then_some(rows.len()),
            lines: rows
                .iter()
                .take(limit)
                .map(|branch| self.branch_line(branch, theme))
                .collect(),
        }
    }

    fn branch_line(&self, branch: &BranchInfo, theme: &Theme) -> Line {
        let mut facts = Vec::new();
        let upstream = branch
            .upstream
            .as_deref()
            .filter(|_| !branch.is_gone && !branch.is_remote);
        if upstream.is_some() {
            let counts = [
                (branch.ahead_count, "ahead", Tone::Ok),
                (branch.behind_count, "behind", Tone::Warn),
            ];
            for (count, word, tone) in counts.into_iter().filter(|(count, ..)| *count > 0) {
                facts.push(chip(format!("{count} {word}"), tone, theme).into_any_element());
            }
        }
        if branch.is_current {
            facts.push(chip("Current", Tone::Primary, theme).into_any_element());
        }
        if branch.is_gone {
            facts.push(chip("Upstream gone", Tone::Danger, theme).into_any_element());
        }
        facts.push(self.ago(branch.last_commit_timestamp));
        let name = with_unseen_shown(&branch.name);
        Line {
            title: format!("Show {name} in the graph"),
            primary: name,
            secondary: with_unseen_shown(&joined(&[&branch.last_author, &branch.last_summary])),
            lead: None,
            facts,
            opens: SurfaceEvent::Go(Destination::Commit {
                repo: self.host.repo.clone().into(),
                oid: branch.tip_commit_id.clone(),
            }),
        }
    }
}

const NO_REMOTE: &str = "This repository has no GitHub remote.";
const REMOTE: Destination = Destination::View {
    view: "work",
    section: Some("remote"),
};

fn bar(label: &str, is_empty: bool, segments: Vec<Segment>, theme: &Theme) -> Vec<AnyElement> {
    if is_empty {
        Vec::new()
    } else {
        vec![segment_bar(label, &segments, theme)]
    }
}

fn caption_line(text: String, theme: &Theme) -> AnyElement {
    caption(text, theme)
        .text_size(TEXT_MICRO)
        .into_any_element()
}

fn go(
    to: Destination,
    cx: &mut Context<DashboardView>,
) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static + use<> {
    crate::ui::on_press(cx, move |_, _, _, cx| cx.emit(SurfaceEvent::Go(to.clone())))
}

fn draw_line(
    card: &str,
    at: usize,
    line: Line,
    theme: &Theme,
    cx: &mut Context<DashboardView>,
) -> AnyElement {
    let opens = line.opens;
    press_area(format!("card-row-{card}-{at}"), line.title, theme)
        .w_full()
        .flex_none()
        .px(px(4.))
        .py(px(3.))
        .children(line.lead.map(|lead| {
            div()
                .flex()
                .flex_none()
                .w(px(14.))
                .justify_center()
                .child(lead)
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .child(div().truncate().child(line.primary))
                .when(!line.secondary.is_empty(), |this| {
                    this.child(
                        caption(line.secondary, theme)
                            .text_size(TEXT_MICRO)
                            .truncate(),
                    )
                }),
        )
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(5.))
                .text_size(TEXT_MICRO)
                .text_color(theme.muted)
                .children(line.facts),
        )
        .on_click(cx.listener(move |_, _, _, cx| cx.emit(opens.clone())))
        .into_any_element()
}

/// Deadlines on each of the next days: a column for a day, today first.
fn draw_deadlines(deadlines: &Deadlines, read: usize, partial: bool, theme: &Theme) -> AnyElement {
    if deadlines.dated() == 0 {
        let none = if partial {
            "None of the tasks read has a due date."
        } else {
            "No task has a due date."
        };
        return caption_line(none.into(), theme);
    }
    let peak = deadlines
        .days
        .iter()
        .map(|day| day.count)
        .max()
        .unwrap_or(0)
        .max(1);
    let none = if partial {
        "nothing due among the tasks read"
    } else {
        "nothing due"
    };
    let columns = deadlines.days.iter().enumerate().map(|(at, day)| {
        let due = if day.count == 0 {
            none.to_string()
        } else {
            tasks_due(day.count)
        };
        let tall = (day.count as f32 / peak as f32).max(0.2);
        let ink = if at < 2 { theme.warn } else { theme.accent };
        div()
            .id(row_id("deadline", at))
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .items_center()
            .gap(px(3.))
            .tooltip(tip(format!("{}: {due}", day.name())))
            .child(
                div()
                    .flex()
                    .items_end()
                    .h(px(32.))
                    .w_full()
                    .rounded(px(2.))
                    .bg(theme.border.opacity(0.5))
                    .when(day.count > 0, |this| {
                        this.child(div().w_full().h(relative(tall)).rounded(px(2.)).bg(ink))
                    }),
            )
            .child(
                div()
                    .text_size(TEXT_MICRO)
                    .text_color(if at == 0 { theme.text } else { theme.muted })
                    .child(day.day.day().to_string()),
            )
    });
    let among = if partial {
        format!(", among the {read} tasks read")
    } else {
        String::new()
    };
    div()
        .flex()
        .flex_col()
        .gap(px(4.))
        .child(caption_line(
            format!("Due in the next {} days{among}", deadlines.days.len()),
            theme,
        ))
        .child(
            div()
                .id("deadlines")
                .debug_selector(|| "deadlines".into())
                .role(Role::Image)
                .aria_label(deadlines.summary(partial))
                .flex()
                .gap(px(2.))
                .children(columns),
        )
        .into_any_element()
}
