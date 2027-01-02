// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The description of a pull request, its checks, what says it can be merged,
//! and the changes that can be made to it.

use waylode_gpui_views::kit::markdown::{Block, Inline, Item};
use waylode_gpui_views::kit::widgets::{checkbox, disclosure, link};

use super::*;
use crate::model::actions::method_words;
use crate::model::facts::{arrange_checks, checks_summary, protection_checklist};
use crate::model::runs::{check_row_action, failed_run_actions};
use crate::model::text::web_address;
use crate::view::desk::{pick, select};
use crate::view::parts::{labelled, panel, section_title, tone_of_bucket};

fn words(inline: &Inline) -> String {
    inline.text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Every task of a description, in the order GitHub counts them.
fn tasks(blocks: &[Block], out: &mut Vec<(bool, String)>) {
    for block in blocks {
        match block {
            Block::List { items, .. } => {
                for Item { done, blocks } in items {
                    if let Some(done) = done {
                        let label = blocks.iter().find_map(|block| match block {
                            Block::Paragraph(text) | Block::Heading(_, text) => Some(words(text)),
                            _ => None,
                        });
                        out.push((*done, label.unwrap_or_default()));
                    }
                    tasks(blocks, out);
                }
            }
            Block::Quote(blocks) => tasks(blocks, out),
            _ => {}
        }
    }
}

fn verdict_tone(verdict: &str) -> Tone {
    match verdict {
        "ready" => Tone::Ok,
        "blocked" => Tone::Danger,
        "warn" => Tone::Warn,
        _ => Tone::Muted,
    }
}

pub(in crate::view) fn risk_tone(risk: &str) -> Tone {
    match risk {
        "low" => Tone::Ok,
        "medium" => Tone::Warn,
        "high" | "critical" => Tone::Danger,
        _ => Tone::Muted,
    }
}

fn files(count: u64) -> String {
    format!("{count} file{}", if count == 1 { "" } else { "s" })
}

impl PullView {
    fn description(
        &mut self,
        pr: &PullRequestDetail,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        if pr.body.trim().is_empty() && !pr.body_truncated {
            return caption("No description.", theme);
        }
        let cut = pr.body_truncated;
        let text = self.prose("description", &pr.body, cut, "description", theme, cx);
        let mut out = column().child(text);
        let mut found = Vec::new();
        tasks(&self.parsed("description", &pr.body).blocks, &mut found);
        // A cut description cannot be written back whole.
        if cut || found.is_empty() {
            return out;
        }
        let done = found.iter().filter(|(done, _)| *done).count();
        out = out.child(section_title(format!("Checklist ({done}/{})", found.len())));
        for (at, (done, label)) in found.into_iter().enumerate() {
            let named = if label.is_empty() {
                format!("Item {}", at + 1)
            } else {
                label.clone()
            };
            let body = pr.body.clone();
            let off = self.blocked().is_some();
            out = out.child(
                checkbox(format!("task-{at}"), named, Some(done), theme)
                    .when(off, |this| this.opacity(0.6))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        let action = PrAction::ToggleChecklistItem {
                            number: this.number,
                            item_index: at as u64,
                            expected_checked: done,
                            expected_body: body.clone(),
                            item_label: label.clone(),
                        };
                        this.run(action, "Checklist updated.", window, cx);
                    })),
            );
        }
        out
    }

    fn open_check(
        &mut self,
        at: usize,
        check: &PullRequestCheckRun,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let key = check_key(check);
        if self.open_check.as_ref() == Some(&key) {
            self.open_check = None;
            cx.notify();
            return;
        }
        if let (false, Some(pr)) = (self.checks.contains_key(&key), self.pr().cloned()) {
            let (link, check) = (self.desk.link.clone(), check.clone());
            let view = cx.new(|cx| CheckView::new(link, at, check, pr, window, cx));
            let heard = cx.subscribe_in(&view, window, Self::hear_inner::<CheckView>);
            self.checks.insert(key.clone(), (view, heard));
        }
        self.open_check = Some(key);
        cx.notify();
    }

    fn check_row(
        &mut self,
        at: usize,
        check: &PullRequestCheckRun,
        all: &[PullRequestCheckRun],
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let key = check_key(check);
        let open = self.open_check.as_ref() == Some(&key);
        let state = if check.conclusion.is_empty() {
            &check.status
        } else {
            &check.conclusion
        };
        let name = if check.workflow_name.is_empty() {
            check.name.clone()
        } else {
            format!("{} / {}", check.workflow_name, check.name)
        };
        let busy = self.check_busy.clone();
        let off = busy
            .as_ref()
            .map(|_| "Another check is being changed")
            .or(self.blocked());
        let action = check_row_action(check, all).map(|action| {
            let running = busy.as_ref() == Some(&action);
            let cancels = matches!(action, CheckAction::CancelRun { .. });
            let label = match (cancels, running) {
                (true, true) => "Cancelling…",
                (true, false) => "Cancel run…",
                (false, true) => "Re-running…",
                (false, false) => "Rerun job…",
            };
            press(
                format!("check-act-{at}"),
                label,
                Tone::Neutral,
                off,
                theme,
                cx,
                move |this: &mut Self, window, cx| this.run_check(action.clone(), window, cx),
            )
        });
        let url = web_address(&check.details_url).map(str::to_string);
        let (row, named) = (check.clone(), check.name.clone());
        let label = if open {
            "Hide diagnostics"
        } else {
            "Logs & annotations"
        };
        column()
            .child(
                line()
                    .child(chip(state.clone(), tone_of_bucket(&check.bucket), theme))
                    .child(div().flex_1().min_w(px(120.)).truncate().child(name))
                    .child(
                        button(format!("check-open-{at}"), label, Tone::Neutral, theme)
                            .aria_expanded(open)
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_check(at, &row, window, cx)
                            })),
                    )
                    .children(action)
                    .children(url.map(|url| {
                        button(format!("check-page-{at}"), "Details", Tone::Neutral, theme)
                            .aria_label(format!("Details of {named} in your browser"))
                            .on_click(cx.listener(move |this, _, _, cx| this.open_url(&url, cx)))
                    })),
            )
            .children(
                self.checks
                    .get(&key)
                    .filter(|_| open)
                    .map(|(view, _)| view.clone()),
            )
    }

    fn checks_card(
        &mut self,
        pr: &PullRequestDetail,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<gpui::Div> {
        if pr.checks.is_empty() {
            return None;
        }
        let (attention, passing) = arrange_checks(&pr.checks);
        let failed = failed_run_actions(&pr.checks);
        let many = failed.len() > 1;
        let busy = self.check_busy.clone();
        let off = busy
            .as_ref()
            .map(|_| "Another check is being changed")
            .or(self.blocked());
        let mut head = line()
            .child(section_title(format!("Checks ({})", pr.checks.len())).flex_1())
            .child(caption(checks_summary(&pr.checks), theme));
        for (at, action) in failed.into_iter().enumerate() {
            let label = match &action {
                _ if busy.as_ref() == Some(&action) => "Re-running…".to_string(),
                CheckAction::RerunFailed { workflow, .. } if many => {
                    format!("Rerun failed ({workflow})…")
                }
                _ => "Rerun failed…".to_string(),
            };
            head = head.child(press(
                format!("checks-rerun-{at}"),
                label,
                Tone::Neutral,
                off,
                theme,
                cx,
                move |this: &mut Self, window, cx| this.run_check(action.clone(), window, cx),
            ));
        }
        let said = self.check_said.as_ref().map(|said| match said {
            Ok(said) => notice("checks-said", said.clone(), Tone::Ok, theme),
            Err(why) => problem_notice("checks-failed", why, theme, cx),
        });
        let mut card = panel(theme).child(head).children(said);
        for (at, check) in attention.iter().enumerate() {
            card = card.child(self.check_row(at, check, &pr.checks, theme, cx));
        }
        if !passing.is_empty() {
            let shown = self.desk.is_open("passing");
            let verb = if shown { "Hide" } else { "Show" };
            card = card.child(
                disclosure(
                    "checks-passed",
                    format!("{verb} {} passed", passing.len()),
                    shown,
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.desk.toggle("passing");
                    cx.notify();
                })),
            );
            if shown {
                for (at, check) in passing.iter().enumerate() {
                    let at = attention.len() + at;
                    card = card.child(self.check_row(at, check, &pr.checks, theme, cx));
                }
            }
        }
        Some(card)
    }

    fn preflight_card(
        &self,
        pr: &PullRequestDetail,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let reading = self.preflight.is_loading();
        let (label, off) = if reading {
            ("Checking…", Some("The preflight is running"))
        } else {
            ("Re-run", self.blocked())
        };
        let report = self.preflight.value();
        let mut card = panel(theme).child(
            line()
                .child(section_title("Local Preflight"))
                .children(report.map(|report| {
                    chip(report.verdict.clone(), verdict_tone(&report.verdict), theme)
                }))
                .child(div().flex_1())
                .child(press(
                    "preflight-run",
                    label,
                    Tone::Neutral,
                    off,
                    theme,
                    cx,
                    |this: &mut Self, window, cx| this.read_preflight(0, None, window, cx),
                )),
        );
        if let Some(why) = self.preflight.error() {
            card = card.child(notice(
                "preflight-failed",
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
            let merge = &report.mergeability;
            card = card.child(
                line()
                    .gap(px(12.))
                    .child(caption(format!("tree: {tree}"), theme))
                    .child(caption(
                        format!("local CI note: {}", report.ci_note.status),
                        theme,
                    ))
                    .child(caption(format!("merge-tree: {}", merge.state), theme)),
            );
            if !merge.conflict_paths.is_empty() {
                let paths: Vec<&str> = merge
                    .conflict_paths
                    .iter()
                    .take(5)
                    .map(String::as_str)
                    .collect();
                card = card.child(div().text_color(theme.danger).child(format!(
                    "Conflicts ({}): {}",
                    merge.conflict_paths_total,
                    paths.join(", ")
                )));
            }
            let bullet = |text: &String, color| {
                div()
                    .text_size(TEXT_META)
                    .text_color(color)
                    .child(format!("• {text}"))
            };
            card = card.children(
                report
                    .blockers
                    .iter()
                    .map(|text| bullet(text, theme.danger)),
            );
            if report.merge_gate_passes == Some(true)
                && !self.merge_blocked()
                && !report.blockers.is_empty()
            {
                card = card.child(caption("This repository's gate policy makes these findings advisory, so Waylode does not hold the merge back.", theme));
            }
            card = card.children(report.warnings.iter().map(|text| bullet(text, theme.warn)));
        } else if reading {
            card = card.child(caption("Running local preflight…", theme));
        }
        let (rules, note) = protection_checklist(pr, report);
        if !rules.is_empty() {
            card = card
                .child(section_title("Branch protection checklist").text_size(TEXT_META))
                .children(rules.into_iter().map(|rule| {
                    line().child(div().flex_1().child(rule.label)).child(chip(
                        rule.detail,
                        rule.tone.widget(),
                        theme,
                    ))
                }));
        }
        card.children(note.map(|note| notice("protection-note", note, Tone::Warn, theme)))
    }

    fn reference(
        &self,
        id: String,
        number: u64,
        pr: &PullRequestDetail,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Stateful<gpui::Div> {
        let order = self.around.order.as_ref();
        let entry = order.and_then(|order| order.order.iter().find(|e| e.number == number));
        let title = entry.map_or(String::new(), |entry| entry.title.clone());
        let url = match entry.filter(|entry| !entry.url.is_empty()) {
            Some(entry) => entry.url.clone(),
            None => match pr.url.rsplit_once('/') {
                Some((base, _)) => format!("{base}/{number}"),
                None => String::new(),
            },
        };
        let listed = self.around.titles.contains_key(&number);
        link(id, format!("#{number}"), theme)
            .aria_label(format!("#{number} {title}"))
            .tooltip(tip(format!("#{number} {title}")))
            .on_click(cx.listener(move |this, _, _, cx| {
                if listed {
                    cx.emit(Word::Select(number));
                } else {
                    this.open_url(&url, cx);
                }
            }))
    }

    fn order_card(
        &self,
        pr: &PullRequestDetail,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let (order, reading) = (self.around.order.clone(), self.around.order_reading);
        let entry = order
            .as_ref()
            .and_then(|order| order.order.iter().find(|e| e.number == self.number))
            .cloned();
        let (label, off) = if reading {
            ("Analyzing…", Some("The merge order is being worked out"))
        } else {
            ("Refresh", None)
        };
        let mut head = line().child(section_title("Cross-PR Merge Order"));
        if let (Some(order), Some(entry)) = (&order, &entry) {
            let caught = !entry.conflicts_with.is_empty() || entry.in_cycle;
            let tone = if caught { Tone::Warn } else { Tone::Muted };
            let rank = format!("#{} of {}", entry.rank, order.order.len());
            head = head
                .child(chip(rank, tone, theme))
                .when(order.from_cache, |this| {
                    this.child(chip("cached", Tone::Muted, theme))
                });
        }
        let mut card = panel(theme).child(head.child(div().flex_1()).child(press(
            "order-run",
            label,
            Tone::Neutral,
            off,
            theme,
            cx,
            |_: &mut Self, _, cx| cx.emit(Word::ReadOrder),
        )));
        if let Some(why) = &self.around.order_error {
            return card.child(notice("order-failed", why.clone(), Tone::Danger, theme));
        }
        let Some(order) = order else {
            return card.child(caption(
                if reading {
                    "Analyzing open pull requests…"
                } else {
                    "Not analyzed: the open pull requests haven't been listed. Refresh to analyze them now."
                },
                theme,
            ));
        };
        if !order.available {
            let why = order.error.clone();
            let why = why.unwrap_or_else(|| "Cross-PR ordering unavailable.".into());
            return card.child(caption(why, theme));
        }
        if let Some(entry) = &entry {
            let mut facts = line().gap(px(12.));
            if entry.depends_on.is_empty() {
                facts = facts.child(caption("no upstream PR dependencies", theme));
            } else {
                facts = facts.child(caption("land first:", theme));
                for number in &entry.depends_on {
                    let id = format!("order-first-{number}");
                    facts = facts.child(self.reference(id, *number, pr, theme, cx));
                }
            }
            let map = if order.devmap_available {
                "active"
            } else {
                "unavailable"
            };
            card = card.child(
                facts
                    .when(entry.in_cycle, |this| {
                        this.child(chip("in dependency cycle", Tone::Warn, theme))
                    })
                    .child(caption(format!("code map: {map}"), theme)),
            );
        }
        let number = self.number;
        for (at, pair) in order.conflicts.iter().enumerate() {
            let peer = if pair.pr_a == number {
                pair.pr_b
            } else if pair.pr_b == number {
                pair.pr_a
            } else {
                continue;
            };
            if pair.state != "conflict" {
                continue;
            }
            let paths: Vec<&str> = pair.paths.iter().take(5).map(String::as_str).collect();
            card = card.child(
                line()
                    .text_size(TEXT_META)
                    .text_color(theme.warn)
                    .child("Conflicts with")
                    .child(self.reference(format!("order-conflict-{at}"), peer, pr, theme, cx))
                    .child(format!(
                        "({}): {}",
                        files(pair.paths_total),
                        paths.join(", ")
                    )),
            );
        }
        card.when(order.truncated, |this| {
            this.child(caption(
                format!(
                    "Analysis truncated ({}/{} pairs checked).",
                    order.pairs_checked, order.pairs_total
                ),
                theme,
            ))
        })
    }

    fn triage_card(&self, theme: &Theme, cx: &mut Context<Self>) -> gpui::Div {
        let report = self.triage.value();
        let reading = self.triage.is_loading();
        let label = match (reading, report.is_some()) {
            (true, _) => "Checking…",
            (_, true) => "Refresh triage",
            _ => "Run local triage",
        };
        let mut head = line().child(section_title("Local triage"));
        if let Some(report) = report {
            let advisor = &report.advisor;
            let stack = advisor.stack_conflict_label.as_deref();
            head = head
                .child(chip(
                    format!("{} risk", report.deterministic_risk),
                    risk_tone(&report.deterministic_risk),
                    theme,
                ))
                .children(
                    advisor
                        .advisory_label
                        .as_ref()
                        .map(|label| chip(format!("Lappi: {label}"), Tone::Info, theme)),
                )
                .children(
                    stack
                        .filter(|label| !label.is_empty() && *label != "none")
                        .map(|label| chip(format!("Stack: {label}"), Tone::Warn, theme)),
                )
                .children(
                    advisor
                        .reviewer_route_label
                        .as_ref()
                        .map(|label| chip(format!("Route: {label}"), Tone::Muted, theme)),
                );
        }
        let mut card = panel(theme).child(head.child(div().flex_1()).child(press(
            "triage-run",
            label,
            Tone::Neutral,
            reading.then_some("The triage is running"),
            theme,
            cx,
            |this: &mut Self, window, cx| this.read_triage(window, cx),
        )));
        if let Some(why) = self.triage.error() {
            card = card.child(notice(
                "triage-failed",
                why.to_string(),
                Tone::Danger,
                theme,
            ));
        }
        let Some(report) = report else {
            return card.child(caption("Computes local diff scope, sibling worktree collisions, and code map impact on this machine. Nothing is uploaded.", theme));
        };
        let (diff, stack) = (&report.diff, &report.stack_conflicts);
        let collisions = &report.collisions;
        let advisor = &report.advisor;
        let plain = |text: &str| text.replace('_', " ");
        let mut facts = vec![
            format!(
                "Diff: {} (+{} −{})",
                files(diff.file_count),
                diff.additions,
                diff.deletions
            ),
            format!(
                "Worktree collisions: {}{}",
                collisions.overlapping_pr_files,
                if collisions.scan_ok {
                    ""
                } else {
                    " (partial scan)"
                }
            ),
        ];
        let over = if stack.overlapping_files > 0 {
            format!(" ({})", files(stack.overlapping_files))
        } else {
            String::new()
        };
        facts.push(format!(
            "Stack overlap: {} PR{}{over}",
            stack.conflicting_prs,
            if stack.conflicting_prs == 1 { "" } else { "s" }
        ));
        facts.push(if report.impact.available {
            format!(
                "Impact: {} ({} edges)",
                files(report.impact.total_impacted_files),
                report.impact.total_impacted_edges
            )
        } else {
            "Impact: unavailable locally".into()
        });
        facts.push(format!(
            "Advisor: {}",
            if !advisor.enabled {
                "off".to_string()
            } else if let Some(label) = &advisor.advisory_label {
                label.clone()
            } else {
                plain(advisor.reason.as_deref().unwrap_or(&advisor.status))
            }
        ));
        card = card.child(
            line()
                .gap(px(12.))
                .children(facts.into_iter().map(|fact| caption(fact, theme))),
        );
        if !collisions.items.is_empty() {
            let paths: Vec<&str> = collisions
                .items
                .iter()
                .take(5)
                .map(|item| item.path.as_str())
                .collect();
            card = card.child(caption(
                format!("Contended paths: {}", paths.join(", ")),
                theme,
            ));
        }
        card.children(
            report
                .reasons
                .iter()
                .map(|why| caption(format!("• {why}"), theme)),
        )
    }

    fn review_form(
        &mut self,
        pr: &PullRequestDetail,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let (count, off, inline) = (self.notes().len(), self.blocked(), self.has_inline());
        let empty = field_text(&self.review, cx).trim().is_empty() && !inline;
        let off_words = off.or(empty.then_some("Write a comment first"));
        let verdict = |id: &'static str,
                       label: &'static str,
                       verdict: PrReviewVerdict,
                       off: Option<&'static str>,
                       cx: &mut Context<Self>| {
            press(
                id,
                label,
                Tone::Neutral,
                off,
                theme,
                cx,
                move |this: &mut Self, window, cx| {
                    let inline = this.include_inline;
                    this.submit_review(verdict, inline, window, cx)
                },
            )
        };
        let placeholder = if inline {
            "Review summary (optional when inline comments are attached)"
        } else {
            "Review comment (required to comment or request changes)"
        };
        self.review
            .update(cx, |field, cx| field.set_placeholder(placeholder, cx));
        let s = if count == 1 { "" } else { "s" };
        let include = self.include_inline;
        panel(theme)
            .when(count > 0, |this| {
                this.child(
                    line()
                        .child(div().flex_1().child(format!(
                            "{count} pending inline comment{s} on {}",
                            short_hash(&pr.head_oid)
                        )))
                        .child(
                            checkbox("review-include", "Include in review", Some(include), theme)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.include_inline = !include;
                                    cx.notify();
                                })),
                        ),
                )
            })
            .child(self.review.clone())
            .child(
                line()
                    .child(verdict(
                        "review-approve",
                        "Approve…",
                        PrReviewVerdict::Approve,
                        off,
                        cx,
                    ))
                    .child(verdict(
                        "review-comment",
                        "Comment…",
                        PrReviewVerdict::Comment,
                        off_words,
                        cx,
                    ))
                    .child(verdict(
                        "review-changes",
                        "Request changes…",
                        PrReviewVerdict::RequestChanges,
                        off_words,
                        cx,
                    )),
            )
    }

    fn merge_form(
        &self,
        pr: &PullRequestDetail,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let (off, method) = (self.blocked(), self.method);
        let methods = [
            PrMergeMethod::Squash,
            PrMergeMethod::Merge,
            PrMergeMethod::Rebase,
        ];
        let offered = self.merge_blocked()
            || (self.preflight.value().is_none() && !self.preflight.is_loading());
        let (delete, over) = (self.delete_branch, self.override_preflight);
        let merge_off = self.merge_off();
        panel(theme).child(
            line()
                .child("Merge as")
                .child(select(
                    "merge-method",
                    "Merge method",
                    method_words(method),
                    off,
                    theme,
                    cx,
                    move |this: &mut Self| {
                        let now = this.method;
                        let rows = methods.into_iter().map(|method| {
                            pick(
                                method_words(method),
                                Some(now == method),
                                move |this: &mut Self, _, cx| {
                                    this.method = method;
                                    cx.notify();
                                },
                            )
                        });
                        rows.collect()
                    },
                ))
                .child(
                    checkbox("merge-delete", "delete branch", Some(delete), theme).on_click(
                        cx.listener(move |this, _, _, cx| {
                            if !this.busy {
                                this.delete_branch = !delete;
                                cx.notify();
                            }
                        }),
                    ),
                )
                .when(offered || over, |this| {
                    this.child(
                        checkbox("merge-override", "override preflight", Some(over), theme)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.busy {
                                    this.override_preflight = !over;
                                    cx.notify();
                                }
                            })),
                    )
                    .when(over, |this| {
                        this.child(div().w(px(220.)).child(self.override_reason.clone()))
                    })
                })
                .child(
                    press(
                        "merge",
                        "Merge…",
                        Tone::Primary,
                        merge_off,
                        theme,
                        cx,
                        |this: &mut Self, window, cx| this.merge(false, window, cx),
                    )
                    .when(merge_off.is_none(), |this| {
                        let pinned = short_hash(&pr.head_oid);
                        this.tooltip(tip(format!("Merge, pinned to {pinned}")))
                    }),
                ),
        )
    }

    fn edit_form(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<gpui::Div> {
        let edit = self.edit.as_ref()?;
        let same = self.edited(cx).is_none();
        let off = self
            .blocked()
            .or(same.then_some("Nothing to save: change the title, the base or the description"));
        Some(
            panel(theme)
                .child(labelled("Title", edit.title.clone(), theme))
                .child(labelled("Base branch", edit.base.clone(), theme))
                .child(if edit.before.body_truncated {
                    caption("The description is longer than shown here, so it can only be edited on GitHub.", theme)
                } else {
                    labelled("Description", edit.body.clone(), theme)
                })
                .child(
                    line()
                        .child(press(
                            "edit-save",
                            "Save changes…",
                            Tone::Primary,
                            off,
                            theme,
                            cx,
                            |this: &mut Self, window, cx| {
                                if let Some(action) = this.edited(cx) {
                                    let done = format!("Saved the changes to #{}.", this.number);
                                    this.run(action, &done, window, cx);
                                }
                            },
                        ))
                        .child(press(
                            "edit-cancel",
                            "Cancel",
                            Tone::Neutral,
                            self.blocked(),
                            theme,
                            cx,
                            |this: &mut Self, window, cx| {
                                let dirty = this.edited(cx).is_some();
                                this.discard(
                                    dirty,
                                    "Discard changes?",
                                    "Your unsaved changes to the title, base or description will be discarded.",
                                    "Discard changes",
                                    window,
                                    cx,
                                    |this, _, cx| {
                                        this.edit = None;
                                        cx.notify();
                                    },
                                );
                            },
                        )),
                ),
        )
    }

    fn other_changes(
        &self,
        pr: &PullRequestDetail,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let (number, off) = (self.number, self.blocked());
        let act = |id: &'static str,
                   label: &'static str,
                   tone: Tone,
                   action: PrAction,
                   done: String,
                   cx: &mut Context<Self>| {
            press(
                id,
                label,
                tone,
                off,
                theme,
                cx,
                move |this: &mut Self, window, cx| this.run(action.clone(), &done, window, cx),
            )
        };
        let mut bar = line();
        if self.edit.is_none() {
            bar = bar.child(press(
                "pull-edit",
                "Edit",
                Tone::Neutral,
                off,
                theme,
                cx,
                |this: &mut Self, window, cx| this.open_edit(window, cx),
            ));
        }
        let draft = pr.is_draft;
        bar = bar.child(act(
            "pull-ready",
            if draft {
                "Mark ready for review…"
            } else {
                "Convert to draft…"
            },
            Tone::Neutral,
            PrAction::Ready {
                number,
                undo: !draft,
            },
            if draft {
                format!("Marked #{number} ready for review.")
            } else {
                format!("Converted #{number} to a draft.")
            },
            cx,
        ));
        for (id, label, rebase, done) in [
            ("pull-update", "Update branch…", false, "Updated"),
            ("pull-rebase", "Rebase branch…", true, "Rebased"),
        ] {
            let action = PrAction::UpdateBranch { number, rebase };
            let done = format!("{done} the branch of #{number}.");
            bar = bar.child(act(id, label, Tone::Neutral, action, done, cx));
        }
        let allowed = self
            .preflight
            .value()
            .map(|report| report.auto_merge_allowed == Some(true));
        if pr.auto_merge_enabled {
            bar = bar.child(act(
                "pull-auto-off",
                "Disable auto-merge…",
                Tone::Neutral,
                PrAction::DisableAutoMerge { number },
                format!("Disabled auto-merge on #{number}."),
                cx,
            ));
        } else if allowed == Some(true) {
            bar = bar.child(press(
                "pull-auto-on",
                "Enable auto-merge…",
                Tone::Neutral,
                self.merge_off(),
                theme,
                cx,
                |this: &mut Self, window, cx| this.merge(true, window, cx),
            ));
        }
        bar = bar.child(act(
            "pull-close",
            "Close…",
            Tone::Danger,
            PrAction::Close { number },
            format!("Closed #{number}."),
            cx,
        ));
        column()
            .child(bar)
            .when(allowed == Some(false) && !pr.auto_merge_enabled, |this| {
                this.child(caption("Auto-merge is off for this repository. Its .gitpulse/pr-gate-policy.json can allow it.", theme))
            })
    }

    pub(super) fn overview(
        &mut self,
        pr: &PullRequestDetail,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let open = pr.state == "OPEN";
        let number = self.number;
        let mut out = column()
            .gap(px(10.))
            .child(self.description(pr, theme, cx))
            .children(self.checks_card(pr, theme, cx));
        if open {
            out = out
                .child(self.preflight_card(pr, theme, cx))
                .child(self.order_card(pr, theme, cx));
        }
        let off = self.blocked();
        out = out
            .child(
                line()
                    .child(press(
                        "pull-worktree",
                        "Open in new worktree",
                        Tone::Neutral,
                        off,
                        theme,
                        cx,
                        |this: &mut Self, window, cx| this.check_out(true, window, cx),
                    ))
                    .child(press(
                        "pull-checkout",
                        "Checkout in place",
                        Tone::Neutral,
                        off,
                        theme,
                        cx,
                        |this: &mut Self, window, cx| this.check_out(false, window, cx),
                    )),
            )
            .child(self.triage_card(theme, cx));
        if open {
            out = out
                .child(self.review_form(pr, theme, cx))
                .child(self.merge_form(pr, theme, cx))
                .children(self.edit_form(theme, cx))
                .child(self.other_changes(pr, theme, cx));
        } else if pr.state == "CLOSED" {
            out = out.child(line().child(press(
                "pull-reopen",
                "Reopen…",
                Tone::Neutral,
                off,
                theme,
                cx,
                move |this: &mut Self, window, cx| {
                    let done = format!("Reopened #{number}.");
                    this.run(PrAction::Reopen { number }, &done, window, cx)
                },
            )));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use waylode_gpui_views::kit::markdown::parse;

    #[test]
    fn tasks_are_counted_as_they_are_written() {
        let text = "- [ ] one\n  - [x] inner\n- plain\n\n> - [ ] quoted\n\n- [x] **last** one";
        let mut found = Vec::new();
        tasks(&parse(text).0, &mut found);
        let found: Vec<(bool, &str)> = found.iter().map(|(d, l)| (*d, l.as_str())).collect();
        assert_eq!(
            found,
            [
                (false, "one"),
                (true, "inner"),
                (false, "quoted"),
                (true, "last one")
            ]
        );
    }
}
