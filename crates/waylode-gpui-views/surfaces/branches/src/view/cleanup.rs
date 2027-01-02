// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Finding branches nobody needs any more, deleting them, and bringing back
//! those that were deleted here.

use std::collections::BTreeSet;
use std::ops::Range;

use gpui::{
    div, prelude::*, px, uniform_list, AnyElement, App, Context, Entity, EventEmitter, FocusHandle,
    Focusable, MouseButton, Role, Subscription, Window,
};
use waylode_gpui_views::kit::dialog::{float, frame, Cancel};
use waylode_gpui_views::kit::format::{date_time, plural};
use waylode_gpui_views::kit::load::Turn;
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META};
use waylode_gpui_views::kit::widgets::{
    button, caption, checkbox, chip, empty, failure, icon_button, loading, notice, row_id, segment,
    segments, tip, Tone,
};
use waylode_gpui_views::kit::{
    icon, DialogSpec, Icon, Load, TextField, TextFieldEvent, Theme, ToastKind,
};

use super::hands::Hands;
use super::merge::Closed;
use super::parts::{dialog_head, disabled_button, remark};
use super::repo::ALREADY_RUNNING;
use crate::backend::Backend;
use crate::model::deadbranch::{age, cleaned, preselect, question, selectable, severity, Filter};
use crate::model::text;
use crate::wire::{DeadbranchBackupInfo, DeadbranchConfig, DeadbranchScanResult, StaleBranchInfo};

const MOST_DAYS: u32 = 365;

struct Banner {
    text: String,
    good: bool,
    backup: Option<String>,
}

pub struct Cleanup {
    hands: Hands,
    path: String,
    on_backups: bool,
    scan: Load<DeadbranchScanResult>,
    scan_turn: Turn,
    backups: Load<Vec<DeadbranchBackupInfo>>,
    backups_turn: Turn,
    selected: BTreeSet<String>,
    query: Entity<TextField>,
    days: Entity<TextField>,
    min_days: u32,
    merged_only: bool,
    check_squash: bool,
    local_only: bool,
    create_backup: bool,
    force: bool,
    busy: bool,
    banner: Option<Banner>,
    focus: FocusHandle,
    _watch: Vec<Subscription>,
}

impl EventEmitter<Closed> for Cleanup {}

impl Focusable for Cleanup {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Cleanup {
    pub fn new(hands: Hands, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let query = cx.new(|cx| {
            TextField::new("cleanup-filter", "Filter branches or authors", cx)
                .placeholder("Filter branches or authors…")
        });
        let days =
            cx.new(|cx| TextField::new("cleanup-days", "Minimum age in days", cx).with_text("30"));
        window.focus(&query.focus_handle(cx), cx);
        let watch = vec![
            cx.subscribe(&query, |_, _, event: &TextFieldEvent, cx| {
                if matches!(event, TextFieldEvent::Changed) {
                    cx.notify();
                }
            }),
            cx.subscribe(&days, |this, _, event: &TextFieldEvent, cx| match event {
                TextFieldEvent::Changed => cx.notify(),
                _ => this.take_days(cx),
            }),
        ];
        let path = hands.repo.read(cx).path().unwrap_or_default().to_string();
        let mut this = Self {
            hands,
            path,
            on_backups: false,
            scan: Load::default(),
            scan_turn: Turn::default(),
            backups: Load::default(),
            backups_turn: Turn::default(),
            selected: BTreeSet::new(),
            query,
            days,
            min_days: 30,
            merged_only: true,
            check_squash: true,
            local_only: true,
            create_backup: true,
            force: false,
            busy: false,
            banner: None,
            focus: cx.focus_handle(),
            _watch: watch,
        };
        this.rescan(cx);
        this.load_backups(cx);
        this
    }

    fn typed_days(&self, cx: &App) -> Option<u32> {
        let days = self.days.read(cx).text().trim().parse().ok()?;
        (days <= MOST_DAYS).then_some(days)
    }

    fn take_days(&mut self, cx: &mut Context<Self>) {
        if let Some(days) = self.typed_days(cx).filter(|days| *days != self.min_days) {
            self.min_days = days;
            self.rescan(cx);
        }
    }

    fn rescan(&mut self, cx: &mut Context<Self>) {
        let config = DeadbranchConfig {
            days_threshold: Some(self.min_days),
            include_remote: Some(!self.local_only),
            merged_only: Some(self.merged_only),
            check_squash: Some(self.check_squash),
        };
        let turn = self.scan_turn.next();
        self.scan.start();
        let ask = self.hands.repo.update(cx, |repo, cx| {
            repo.ask(move |b, r| b.deadbranch_scan(r, &config), cx)
        });
        cx.spawn(async move |this, cx| {
            let answer = ask.await;
            // An error here means that the dialog closed.
            let _ = this.update(cx, |this, cx| {
                if this.scan_turn.is_current(turn) {
                    // Nothing from an older scan can stay ticked.
                    this.selected = answer
                        .as_ref()
                        .map(|scan| preselect(&scan.branches))
                        .unwrap_or_default();
                    this.scan.finish(answer);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn load_backups(&mut self, cx: &mut Context<Self>) {
        let turn = self.backups_turn.next();
        self.backups.start();
        let ask = self
            .hands
            .repo
            .update(cx, |repo, cx| repo.ask(|b, r| b.deadbranch_backups(r), cx));
        cx.spawn(async move |this, cx| {
            let answer = ask.await;
            // An error here means that the dialog closed.
            let _ = this.update(cx, |this, cx| {
                if this.backups_turn.is_current(turn) {
                    this.backups.finish(answer);
                    cx.notify();
                }
            });
        })
        .detach();
        cx.notify();
    }

    fn shown(&self, cx: &App) -> Vec<&StaleBranchInfo> {
        let query = self.query.read(cx).text();
        let filter = Filter {
            query: &query,
            min_days: self.min_days,
            merged_only: self.merged_only,
            local_only: self.local_only,
        };
        let all = self.scan.value().map_or(&[][..], |scan| &scan.branches);
        all.iter().filter(|branch| filter.takes(branch)).collect()
    }

    fn toggle_all(&mut self, cx: &mut Context<Self>) {
        let all: Vec<String> = self
            .shown(cx)
            .into_iter()
            .filter(|branch| selectable(branch))
            .map(|branch| branch.full_ref.clone())
            .collect();
        if all.iter().all(|name| self.selected.contains(name)) {
            self.selected.clear();
        } else {
            self.selected.extend(all);
        }
        cx.notify();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(Closed);
    }

    fn clean(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let all = self.scan.value().map_or(&[][..], |scan| &scan.branches);
        let chosen: Vec<&StaleBranchInfo> = all
            .iter()
            .filter(|branch| self.selected.contains(&branch.full_ref))
            .collect();
        if chosen.is_empty() || self.busy {
            return;
        }
        let (force, backup) = (self.force, self.create_backup);
        let count = plural(chosen.len(), "branch", "branches");
        let ask = DialogSpec::confirm(
            format!("Delete {count}?"),
            question(&chosen, backup, force),
            format!("Delete {count}"),
        )
        .destructive();
        let refs: Vec<String> = chosen.iter().map(|one| one.full_ref.clone()).collect();
        self.busy = true;
        self.banner = None;
        cx.notify();
        let (view, path) = (cx.entity(), self.path.clone());
        self.hands.run(window, cx, async move |hands, cx| {
            let wanted = refs.len();
            let answer = if hands.confirm(ask, cx).await {
                let change =
                    move |b: &dyn Backend, r: &str| b.deadbranch_clean(r, &refs, force, backup);
                Some(hands.act(&path, "branch", change, cx).await)
            } else {
                None
            };
            let done = match answer {
                None => None,
                Some(Ok(done)) => {
                    let done = done.output;
                    if !done.deleted.is_empty() {
                        hands.say(ToastKind::Info, cleaned(done.deleted.len(), wanted), cx);
                    }
                    Some(Banner {
                        text: with_failures(done.message, &done.failed),
                        good: done.failed.is_empty(),
                        backup: done.backup_path.filter(|_| !done.deleted.is_empty()),
                    })
                }
                Some(Err(why)) => Some(Banner {
                    text: refused("clean", &why),
                    good: false,
                    backup: None,
                }),
            };
            finish(&view, &hands, &path, done, cx);
        });
    }

    fn restore(&mut self, backup: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.banner = None;
        cx.notify();
        let (view, path) = (cx.entity(), self.path.clone());
        self.hands.run(window, cx, async move |hands, cx| {
            let change = move |b: &dyn Backend, r: &str| b.deadbranch_restore(r, &backup, None);
            let banner = match hands.act(&path, "branch", change, cx).await {
                Ok(done) => {
                    let done = done.output;
                    if !done.restored.is_empty() {
                        let count = plural(done.restored.len(), "branch", "branches");
                        hands.say(ToastKind::Info, format!("Restored {count}."), cx);
                    }
                    Banner {
                        text: with_failures(done.message, &done.failed),
                        good: done.failed.is_empty(),
                        backup: None,
                    }
                }
                Err(why) => Banner {
                    text: refused("restore", &why),
                    good: false,
                    backup: None,
                },
            };
            finish(&view, &hands, &path, Some(banner), cx);
        });
    }

    fn row(
        &self,
        at: usize,
        branch: &StaleBranchInfo,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let can = selectable(branch);
        let mut marks = Vec::new();
        let mut mark = |on: bool, text: &str, tone| {
            if on {
                marks.push(chip(text.to_string(), tone, theme));
            }
        };
        mark(branch.is_remote, "remote", Tone::Info);
        mark(branch.is_protected, "protected", Tone::Warn);
        mark(branch.is_current_or_worktree, "worktree in-use", Tone::Warn);
        mark(branch.is_wip, "WIP", Tone::Neutral);
        let merged = if branch.merged_by_tree {
            chip("Squash-merged", Tone::Ok, theme)
                .id(row_id("cleanup-squashed", at))
                .tooltip(tip(
                    "All changes incorporated into trunk via squash/rebase merge",
                ))
                .into_any_element()
        } else if branch.is_merged {
            chip("Merged", Tone::Ok, theme).into_any_element()
        } else {
            chip("Unmerged", Tone::Warn, theme).into_any_element()
        };
        let id = row_id("cleanup-select", at);
        let tick = if can {
            let name = branch.full_ref.clone();
            let on = self.selected.contains(&name);
            checkbox(id, "", Some(on), theme)
                .aria_label(format!("Select {}", branch.short_name))
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.selected.remove(&name) {
                        this.selected.insert(name.clone());
                    }
                    cx.notify();
                }))
        } else {
            div().id(id).w(px(20.))
        };
        let author = if branch.last_author.is_empty() {
            "Unknown".to_string()
        } else {
            branch.last_author.clone()
        };
        div()
            .id(row_id("cleanup-row", at))
            .role(Role::ListItem)
            .aria_label(branch.name.clone())
            .w_full()
            .h(px(44.))
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .when(!can, |this| this.opacity(0.55))
            .child(div().flex_none().w(px(22.)).child(tick))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .flex()
                            .gap(px(5.))
                            .items_center()
                            .child(div().min_w_0().truncate().child(branch.short_name.clone()))
                            .children(marks),
                    )
                    .child(caption(branch.last_summary.clone(), theme).truncate()),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .w(px(150.))
                    .gap(px(4.))
                    .child(merged)
                    .children(
                        (branch.upstream_gone && !branch.is_merged).then(|| {
                            chip("Upstream gone", Tone::Warn, theme)
                                .id(row_id("cleanup-gone", at))
                                .tooltip(tip("The upstream was deleted, but nothing shows this branch's commits reached the default branch"))
                        }),
                    ),
            )
            .child(
                div().flex_none().w(px(96.)).child(chip(
                    age(branch.age_days),
                    severity(&branch.severity),
                    theme,
                )),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(120.))
                    .truncate()
                    .text_size(TEXT_META)
                    .text_color(theme.muted)
                    .child(author),
            )
            .into_any_element()
    }

    fn clean_tab(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let scan = self.scan.value();
        let fact = |label: String, value: Option<usize>| {
            div()
                .flex_1()
                .child(caption(label, theme))
                .child(value.map_or_else(|| "—".to_string(), |value| value.to_string()))
        };
        let counts = div()
            .flex()
            .flex_none()
            .gap(px(8.))
            .child(fact(
                "Branches scanned".into(),
                scan.map(|s| s.total_scanned),
            ))
            .child(fact(
                format!("Stale (>{}d)", self.min_days),
                scan.map(|s| s.stale_count),
            ))
            .child(fact("Total merged".into(), scan.map(|s| s.merged_count)))
            .child(fact(
                "Squash-merged (merge-tree)".into(),
                scan.map(|s| s.squash_merged_count),
            ));
        let wrong = self.typed_days(cx).is_none();
        let scanning = self.scan.is_loading();
        let flag = |id, label, on, cx: &mut Context<Self>, set: fn(&mut Self)| {
            checkbox(id, label, Some(on), theme).on_click(cx.listener(move |this, _, _, cx| {
                set(this);
                this.rescan(cx);
            }))
        };
        let rescan = if scanning {
            disabled_button("cleanup-rescan", "Scanning…", "It is running.", theme)
        } else {
            button("cleanup-rescan", "Rescan", Tone::Neutral, theme)
                .on_click(cx.listener(|this, _, _, cx| this.rescan(cx)))
        };
        let filters = div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(8.))
            .child(div().w(px(230.)).child(self.query.clone()))
            .child("Min age:")
            .child(div().w(px(56.)).child(self.days.clone()))
            .child("days")
            .child(flag("cleanup-merged", "Merged only", self.merged_only, cx, |this| {
                this.merged_only = !this.merged_only;
            }))
            .child(
                flag("cleanup-squash", "Check squash-merges", self.check_squash, cx, |this| {
                    this.check_squash = !this.check_squash;
                })
                .tooltip(tip("Use git merge-tree to check if changes were incorporated via GitHub/GitLab squash merge")),
            )
            .child(flag("cleanup-local", "Local only", self.local_only, cx, |this| {
                this.local_only = !this.local_only;
            }))
            .child(rescan);
        let shown = self.shown(cx);
        let count = shown.len();
        let can: Vec<_> = shown.iter().filter(|branch| selectable(branch)).collect();
        let all_on = !can.is_empty() && can.iter().all(|b| self.selected.contains(&b.full_ref));
        let any_on = can.iter().any(|b| self.selected.contains(&b.full_ref));
        let can = can.len();
        let body = match (self.scan.error(), scan) {
            (Some(why), _) if !scanning => failure(
                "cleanup-failed",
                "Couldn't scan branches, so none is shown as stale or clean",
                why,
                button("cleanup-retry", "Try again", Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.rescan(cx))),
                theme,
            )
            .into_any_element(),
            (_, None) => loading(
                "cleanup-loading",
                "Scanning branches and squash-merges…",
                theme,
                cx,
            )
            .into_any_element(),
            _ if count == 0 => empty(
                "cleanup-empty",
                "No candidate stale branches found",
                "Nothing in this repository matches the current filters.",
                theme,
            )
            .into_any_element(),
            _ => div()
                .flex_1()
                .min_h(px(160.))
                .flex()
                .flex_col()
                .child(
                    div().flex().flex_none().px(px(8.)).child(
                        checkbox(
                            "cleanup-all",
                            "Select all",
                            if any_on && !all_on {
                                None
                            } else {
                                Some(all_on)
                            },
                            theme,
                        )
                        .aria_label("Select all candidate branches")
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_all(cx))),
                    ),
                )
                .child(
                    uniform_list(
                        "cleanup-rows",
                        count,
                        cx.processor(|this, range: Range<usize>, window, cx| {
                            let theme = Theme::of(window, cx);
                            let rows: Vec<StaleBranchInfo> = this
                                .shown(cx)
                                .into_iter()
                                .skip(range.start)
                                .take(range.len())
                                .cloned()
                                .collect();
                            range
                                .zip(&rows)
                                .map(|(at, branch)| this.row(at, branch, &theme, cx))
                                .collect::<Vec<_>>()
                        }),
                    )
                    .flex_1(),
                )
                .into_any_element(),
        };
        let warnings = scan.into_iter().flat_map(|scan| {
            let lines = scan.warnings.iter();
            lines.map(|line| {
                remark(Icon::AlertTriangle, line.clone(), Tone::Warn, theme).into_any_element()
            })
        });
        let selected = self.selected.len();
        let label = format!("Clean selected ({selected})");
        let go = if self.busy {
            disabled_button("cleanup-run", "Cleaning…", "It is running.", theme)
        } else if scanning {
            disabled_button("cleanup-run", label, "The scan is not finished.", theme)
        } else if selected == 0 {
            disabled_button("cleanup-run", label, "No branch is selected.", theme)
        } else {
            button("cleanup-run", label, Tone::Danger, theme)
                .on_click(cx.listener(|this, _, window, cx| this.clean(window, cx)))
        };
        let foot = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(12.))
            .child(
                checkbox(
                    "cleanup-backup",
                    "Create backup file before deletion",
                    Some(self.create_backup),
                    theme,
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.create_backup = !this.create_backup;
                    cx.notify();
                })),
            )
            .child(
                checkbox(
                    "cleanup-force",
                    "Force delete (-D)",
                    Some(self.force),
                    theme,
                )
                .tooltip(tip("Bypass git's -d refusal for unmerged branches."))
                .on_click(cx.listener(|this, _, _, cx| {
                    this.force = !this.force;
                    cx.notify();
                })),
            )
            .child(div().flex_1())
            .child(caption(
                format!("{selected} selected, {can} can be selected here"),
                theme,
            ))
            .child(go);
        let mut out = vec![counts.into_any_element(), filters.into_any_element()];
        if wrong {
            let text = format!("Enter a number of days from 0 to {MOST_DAYS}.");
            out.push(notice("cleanup-days-problem", text, Tone::Warn, theme).into_any_element());
        }
        out.extend(warnings);
        out.push(body);
        out.push(foot.into_any_element());
        out
    }

    fn backups_tab(&self, theme: &Theme, cx: &mut Context<Self>) -> Vec<AnyElement> {
        if let Some(why) = self.backups.error().filter(|_| !self.backups.is_loading()) {
            let retry = button("backups-retry", "Try again", Tone::Neutral, theme)
                .on_click(cx.listener(|this, _, _, cx| this.load_backups(cx)));
            let what = "Couldn't read branch backups";
            return vec![failure("backups-failed", what, why, retry, theme).into_any_element()];
        }
        let Some(backups) = self.backups.value() else {
            return vec![
                loading("backups-loading", "Reading backups…", theme, cx).into_any_element()
            ];
        };
        if backups.is_empty() {
            let detail =
                "Backups are created whenever branches are cleaned with the backup option on.";
            return vec![
                empty("backups-empty", "No branch backups found", detail, theme).into_any_element(),
            ];
        }
        let list = uniform_list(
            "backup-rows",
            backups.len(),
            cx.processor(|this, range: Range<usize>, window, cx| {
                let theme = Theme::of(window, cx);
                let all = this.backups.value().map_or(&[][..], Vec::as_slice);
                range
                    .filter_map(|at| Some((at, all.get(at)?)))
                    .map(|(at, backup)| {
                        let path = backup.path.clone();
                        let id = row_id("backup-restore", at);
                        let go = if this.busy {
                            disabled_button(id, "Restore all", "Something is running.", &theme)
                        } else {
                            button(id, "Restore all", Tone::Neutral, &theme).on_click(cx.listener(
                                move |this, _, window, cx| this.restore(path.clone(), window, cx),
                            ))
                        };
                        let at = i64::try_from(backup.timestamp).unwrap_or(0);
                        div()
                            .w_full()
                            .h(px(48.))
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(icon(Icon::Archive, px(14.), theme.muted))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .child(div().truncate().child(format!(
                                        "{} — {}",
                                        backup.filename,
                                        plural(backup.branch_count, "branch", "branches")
                                    )))
                                    .child(
                                        caption(
                                            format!("Created {} · {}", date_time(at), backup.path),
                                            &theme,
                                        )
                                        .font_family(CODE_FONT)
                                        .truncate(),
                                    ),
                            )
                            .child(go)
                    })
                    .collect::<Vec<_>>()
            }),
        )
        .flex_1()
        .min_h(px(200.));
        vec![
            caption(
                "Backups contain exact branch tips and SHAs for instant restoration.",
                theme,
            )
            .into_any_element(),
            list.into_any_element(),
        ]
    }
}

fn refused(verb: &str, why: &str) -> String {
    if why == ALREADY_RUNNING {
        "Another branch change is still running. Try again when it is done.".into()
    } else {
        text::failure(verb, "the branches", why)
    }
}

fn with_failures(mut text: String, failed: &[(String, String)]) -> String {
    for (name, why) in failed {
        text.push_str(&format!("\n{name}: {why}"));
    }
    text
}

/// Shows what came of it, in the dialog or, when it closed, in a toast.
fn finish(
    view: &Entity<Cleanup>,
    hands: &Hands,
    path: &str,
    banner: Option<Banner>,
    cx: &mut gpui::AsyncWindowContext,
) {
    let here = hands
        .repo
        .read_with(cx, |repo, _| repo.path() == Some(path));
    if let Some(banner) = banner.as_ref().filter(|_| !here) {
        let name = path.rsplit('/').next().unwrap_or(path);
        let backup = banner.backup.as_deref();
        let backup = backup.map_or_else(String::new, |path| format!(" Backup: {path}"));
        hands.say(
            ToastKind::Info,
            format!("{name}: {}{backup}", banner.text),
            cx,
        );
    }
    view.update(cx, |this, cx| {
        this.busy = false;
        if banner.is_some() && here {
            this.rescan(cx);
            this.load_backups(cx);
        }
        this.banner = banner;
        cx.notify();
    });
}

impl Render for Cleanup {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        let close = icon_button("cleanup-close", Icon::X, "Close dialog", &theme)
            .on_click(cx.listener(|this, _, _, cx| this.close(cx)));
        let backups = match (self.backups.error(), self.backups.value()) {
            (None, Some(all)) => format!("Backups ({})", all.len()),
            _ => "Backups (?)".to_string(),
        };
        let tab = |id, label: String, on: bool, cx: &mut Context<Self>| {
            segment(id, label, self.on_backups == on, &theme).on_click(cx.listener(
                move |this, _, _, cx| {
                    this.on_backups = on;
                    cx.notify();
                },
            ))
        };
        let tabs = segments("cleanup-tabs", "Clean stale branches", &theme)
            .child(tab("cleanup-tab-clean", "Scan & clean".into(), false, cx))
            .child(tab("cleanup-tab-backups", backups, true, cx));
        let banner = self.banner.as_ref().map(|banner| {
            let tone = if banner.good { Tone::Ok } else { Tone::Danger };
            notice("cleanup-banner", banner.text.clone(), tone, &theme).children(
                banner.backup.clone().filter(|_| !self.busy).map(|path| {
                    button(
                        "cleanup-undo",
                        "Undo and restore branches",
                        Tone::Neutral,
                        &theme,
                    )
                    .on_click(cx.listener(move |this, _, window, cx| {
                        // This button goes with its notice.
                        window.focus(&this.focus, cx);
                        this.restore(path.clone(), window, cx);
                    }))
                }),
            )
        });
        let body = if self.on_backups {
            self.backups_tab(&theme, cx)
        } else {
            self.clean_tab(&theme, cx)
        };
        let view = cx.entity();
        let content = frame("cleanup", "Clean stale branches", px(860.), &theme)
            .h(gpui::relative(0.8))
            .track_focus(&self.focus)
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_action(cx.listener(|this, _: &Cancel, _, cx| this.close(cx)))
            .child(dialog_head("Clean stale branches", close))
            .child(caption(
                "Safely identify and remove stale or merged Git branches with automatic backups and squash-merge detection.",
                &theme,
            ))
            .child(div().flex().flex_none().child(tabs))
            .children(banner)
            .children(body);
        float(content, window, move |_, cx| {
            view.update(cx, |this, cx| this.close(cx));
        })
    }
}
