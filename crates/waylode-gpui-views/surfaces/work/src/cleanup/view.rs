// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

use std::collections::HashSet;

use gpui::{
    div, prelude::*, px, AnyElement, App, Context, EventEmitter, FocusHandle, Focusable, Window,
};
use waylode_gpui_views::kit::drag::keep_focus;
use waylode_gpui_views::kit::format::short_hash;
use waylode_gpui_views::kit::theme::CODE_FONT;
use waylode_gpui_views::kit::widgets::{
    caption, checkbox, chip, heading, loading, notice, row_id, surface, tip, toolbar, Tone,
};
use waylode_gpui_views::kit::{icon, DialogSpec, Icon, SurfaceEvent, Theme};

use super::model::{branches_add_up, delete_branches, delete_tags, tags_add_up, Undo};
use crate::backend::Host;
use crate::text::{count, failure, with_unseen_shown};
use crate::ui::{button_if, confirm, run, Asking, Asks, Page};
use crate::wire::{BranchCleanupPlan, TagCleanupPlan};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Busy {
    Branches,
    Clean,
    Tags,
    TagClean,
    Undo,
}

#[derive(Clone, Copy)]
enum Block {
    Notice,
    Undo,
    BranchHead,
    Branch(usize),
    BranchFoot,
    TagHead,
    Retained(usize),
    RetainedCut,
    TagsFree,
    Tag(usize),
    TagFoot,
}

pub struct CleanupView {
    host: Host,
    focus: FocusHandle,
    asking: Asking,
    page: Page,
    blocks: Vec<Block>,
    branches: Option<BranchCleanupPlan>,
    /// Chosen by name: a new scan starts from its own list.
    picked: HashSet<String>,
    tags: Option<TagCleanupPlan>,
    /// Starts empty: a tag is often kept on purpose.
    picked_tags: HashSet<String>,
    busy: Option<Busy>,
    notice: Option<(String, Tone)>,
    undo: Option<Undo>,
}

impl EventEmitter<SurfaceEvent> for CleanupView {}

impl Focusable for CleanupView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Asks for CleanupView {
    fn asking(&mut self) -> &mut Asking {
        &mut self.asking
    }
}

/// Names written out in a question; the rest are counted.
const NAMED: usize = 200;

fn name_list(names: &[String]) -> String {
    let mut lines: Vec<String> = names
        .iter()
        .take(NAMED)
        .map(|name| with_unseen_shown(name))
        .collect();
    if names.len() > NAMED {
        lines.push(format!("and {} more", names.len() - NAMED));
    }
    lines.join("\n")
}

fn branches(number: usize) -> &'static str {
    if number == 1 {
        "branch"
    } else {
        "branches"
    }
}

fn toggle(set: &mut HashSet<String>, name: &str) {
    if !set.remove(name) {
        set.insert(name.into());
    }
}

impl CleanupView {
    /// Reads nothing by itself: a scan is asked for.
    pub fn new(host: Host, window: &mut Window, cx: &mut Context<Self>) -> Self {
        keep_focus(window, cx);
        Self {
            host,
            focus: cx.focus_handle(),
            asking: Asking::default(),
            page: Page::default(),
            blocks: Vec::new(),
            branches: None,
            picked: HashSet::new(),
            tags: None,
            picked_tags: HashSet::new(),
            busy: None,
            notice: None,
            undo: None,
        }
    }

    fn scan_branches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(Busy::Branches);
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.branch_cleanup_plan(&repo),
            |view, plan, _, _| {
                view.busy = None;
                match plan {
                    Ok(plan) => {
                        view.picked = plan.candidates.iter().map(|it| it.name.clone()).collect();
                        view.branches = Some(plan);
                    }
                    Err(error) => view.say_failed("scan", "branches", &error),
                }
            },
        );
        cx.notify();
    }

    fn scan_tags(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        self.busy = Some(Busy::Tags);
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| backend.tag_cleanup_plan(&repo),
            |view, plan, _, _| {
                view.busy = None;
                match plan {
                    Ok(plan) => {
                        view.picked_tags.clear();
                        view.tags = Some(plan);
                    }
                    Err(error) => view.say_failed("scan", "tags", &error),
                }
            },
        );
        cx.notify();
    }

    fn say_failed(&mut self, verb: &str, object: &str, error: &str) {
        self.notice = Some((
            with_unseen_shown(&failure(verb, object, error)),
            Tone::Danger,
        ));
    }

    fn clean_branches(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.branches.as_ref().filter(|plan| branches_add_up(plan)) else {
            return;
        };
        let picked = plan
            .candidates
            .iter()
            .filter(|it| self.picked.contains(&it.name));
        let picked: Vec<_> = picked.cloned().collect();
        if picked.is_empty() || self.busy.is_some() {
            return;
        }
        let names: Vec<_> = picked.iter().map(|it| it.name.clone()).collect();
        let (number, noun) = (names.len(), branches(names.len()));
        let title = format!("Delete {number} merged {noun}?");
        let message = format!(
            "Delete {number} merged local {noun}?\n\n{}",
            name_list(&names)
        );
        let spec = DialogSpec::confirm(title, message, "Delete").destructive();
        confirm(self, spec, window, cx, |view, window, cx| {
            if view.busy.is_some() {
                return;
            }
            view.busy = Some(Busy::Clean);
            view.notice = None;
            let repo = view.host.repo.clone();
            run(
                &view.host.backend.clone(),
                window,
                cx,
                move |backend| delete_branches(backend, &repo, &picked),
                |view, done, window, cx| {
                    view.busy = None;
                    let tone = if done.failures.is_empty() {
                        Tone::Ok
                    } else {
                        Tone::Warn
                    };
                    let text = done.summary("merged branch", "merged branches");
                    view.notice = Some((with_unseen_shown(&text), tone));
                    if let Some(undo) = Undo::offer(done.tips) {
                        view.undo = Some(undo);
                    }
                    cx.emit(SurfaceEvent::RepositoryChanged(
                        view.host.repo.clone().into(),
                    ));
                    view.scan_branches(window, cx);
                },
            );
        });
    }

    fn clean_tags(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(plan) = self.tags.as_ref().filter(|plan| tags_add_up(plan)) else {
            return;
        };
        let picked = plan
            .candidates
            .iter()
            .filter(|tag| self.picked_tags.contains(&tag.name));
        let names: Vec<String> = picked.map(|tag| tag.name.clone()).collect();
        if names.is_empty() || self.busy.is_some() {
            return;
        }
        let base = with_unseen_shown(plan.compared_to.as_deref().unwrap_or("the base"));
        let tags = count(names.len(), "tag");
        let message = format!(
            "Delete {tags} whose commits are already in {base}?\n\n{}",
            name_list(&names)
        );
        let spec = DialogSpec::confirm(format!("Delete {tags}?"), message, "Delete").destructive();
        confirm(self, spec, window, cx, |view, window, cx| {
            if view.busy.is_some() {
                return;
            }
            view.busy = Some(Busy::TagClean);
            view.notice = None;
            let repo = view.host.repo.clone();
            run(
                &view.host.backend.clone(),
                window,
                cx,
                move |backend| delete_tags(backend, &repo, &names),
                |view, done, window, cx| {
                    view.busy = None;
                    let tone = if done.failures.is_empty() {
                        Tone::Ok
                    } else {
                        Tone::Warn
                    };
                    view.notice = Some((with_unseen_shown(&done.summary("tag", "tags")), tone));
                    cx.emit(SurfaceEvent::RepositoryChanged(
                        view.host.repo.clone().into(),
                    ));
                    view.scan_tags(window, cx);
                },
            );
        });
    }

    fn undo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy.is_some() {
            return;
        }
        let Some(undo) = self.undo.clone() else {
            return;
        };
        self.busy = Some(Busy::Undo);
        let repo = self.host.repo.clone();
        run(
            &self.host.backend.clone(),
            window,
            cx,
            move |backend| undo.run(backend, &repo),
            |view, done, window, cx| {
                view.busy = None;
                let tone = if done.ok { Tone::Ok } else { Tone::Warn };
                view.notice = Some((with_unseen_shown(&done.message), tone));
                view.undo = done.rest;
                cx.emit(SurfaceEvent::RepositoryChanged(
                    view.host.repo.clone().into(),
                ));
                view.scan_branches(window, cx);
            },
        );
        cx.notify();
    }

    fn blocked(&self) -> Option<&'static str> {
        self.busy.map(|busy| match busy {
            Busy::Branches => "Branches are being scanned.",
            Busy::Tags => "Tags are being measured.",
            Busy::Clean | Busy::TagClean => "A deletion is running.",
            Busy::Undo => "Branches are being restored.",
        })
    }

    fn lay_out(&self) -> Vec<Block> {
        let mut out = Vec::new();
        out.extend(self.notice.is_some().then_some(Block::Notice));
        out.extend(self.undo.is_some().then_some(Block::Undo));
        out.push(Block::BranchHead);
        if let Some(plan) = &self.branches {
            out.extend((0..plan.candidates.len()).map(Block::Branch));
            out.push(Block::BranchFoot);
        }
        out.push(Block::TagHead);
        if let Some(plan) = &self.tags {
            out.extend((0..plan.retained.len()).map(Block::Retained));
            out.extend((plan.retained.len() < plan.retained_count).then_some(Block::RetainedCut));
            out.extend((plan.total_tags > 0).then_some(Block::TagsFree));
            out.extend((0..plan.candidates.len()).map(Block::Tag));
            out.push(Block::TagFoot);
        }
        out
    }

    fn draw_block(&mut self, at: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = &Theme::of(window, cx);
        let Some(block) = self.blocks.get(at).copied() else {
            return div().into_any_element();
        };
        let content = match block {
            Block::Notice => match self.notice.clone() {
                Some((text, tone)) => {
                    notice("cleanup-notice", text, tone, theme).into_any_element()
                }
                None => div().into_any_element(),
            },
            Block::Undo => {
                let text = self
                    .undo
                    .as_ref()
                    .map(|undo| with_unseen_shown(&undo.message))
                    .unwrap_or_default();
                let press = cx.listener(|view, _, window, cx| view.undo(window, cx));
                notice("cleanup-undo-offer", text, Tone::Neutral, theme)
                    .child(button_if(
                        "cleanup-undo",
                        "Undo",
                        Tone::Neutral,
                        self.blocked(),
                        theme,
                        press,
                    ))
                    .into_any_element()
            }
            Block::BranchHead => self.draw_branch_head(theme, cx),
            Block::Branch(at) => self.draw_branch(at, theme, cx),
            Block::BranchFoot => self.draw_branch_foot(theme, cx),
            Block::TagHead => self.draw_tag_head(theme, cx),
            Block::Retained(at) => self.draw_retained(at, theme),
            Block::RetainedCut => {
                let plan = self.tags.as_ref();
                let (shown, all) =
                    plan.map_or((0, 0), |plan| (plan.retained.len(), plan.retained_count));
                caption(
                    format!("Showing {shown} of {all} tags holding work."),
                    theme,
                )
                .text_color(theme.warn)
                .into_any_element()
            }
            Block::TagsFree => self.draw_tags_free(theme),
            Block::Tag(at) => self.draw_tag(at, theme, cx),
            Block::TagFoot => self.draw_tag_foot(theme, cx),
        };
        let row = matches!(block, Block::Branch(_) | Block::Tag(_) | Block::Retained(_));
        div()
            .px(px(16.))
            .pb(px(if row { 2. } else { 8. }))
            .child(content)
            .into_any_element()
    }

    fn draw_branch_head(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let plan = self.branches.as_ref();
        let number = plan.map(|plan| {
            let text = format!(
                "{} eligible / {} local",
                plan.candidates.len(),
                plan.total_local_branches
            );
            chip(text, Tone::Neutral, theme)
        });
        let scan = cx.listener(|view, _, window, cx| view.scan_branches(window, cx));
        let inconsistent = plan.is_some_and(|plan| !branches_add_up(plan)).then(|| {
            notice(
                "cleanup-branches-odd",
                "Cleanup coverage is inconsistent; deletion is disabled.",
                Tone::Danger,
                theme,
            )
        });
        let busy = matches!(self.busy, Some(Busy::Branches | Busy::Clean));
        let state = if busy {
            Some(
                loading(
                    "cleanup-branches-busy",
                    "Inspecting Git refs\u{2026}",
                    theme,
                    cx,
                )
                .into_any_element(),
            )
        } else if plan.is_none() {
            Some(
                caption("Not scanned yet. Scan branches builds the plan.", theme)
                    .into_any_element(),
            )
        } else {
            plan.filter(|plan| plan.candidates.is_empty()).map(|_| {
                caption("No merged local branches need cleanup.", theme).into_any_element()
            })
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(icon(Icon::GitBranch, px(14.), theme.accent))
                    .child(heading("Branch cleanup", 3, theme))
                    .children(number)
                    .child(div().flex_1())
                    .child(button_if(
                        "cleanup-scan-branches",
                        "Scan branches",
                        Tone::Neutral,
                        self.blocked(),
                        theme,
                        scan,
                    )),
            )
            .child(caption(
                "Dry-run first; current, default, worktree, and unmerged branches stay protected.",
                theme,
            ))
            .children(inconsistent)
            .children(state)
            .into_any_element()
    }

    fn draw_branch(&self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(it) = self
            .branches
            .as_ref()
            .and_then(|plan| plan.candidates.get(at))
        else {
            return div().into_any_element();
        };
        let name = it.name.clone();
        let shown = with_unseen_shown(&name);
        let on = self.picked.contains(&name);
        div()
            .id(row_id("cleanup-branch-row", at))
            .flex()
            .items_center()
            .gap(px(8.))
            .h(theme.row_height())
            .child(
                pick(row_id("cleanup-branch", at), &shown, on, theme).on_click(cx.listener(
                    move |view, _, _, cx| {
                        toggle(&mut view.picked, &name);
                        cx.notify();
                    },
                )),
            )
            .child(
                div()
                    .flex_none()
                    .max_w(px(360.))
                    .truncate()
                    .font_family(CODE_FONT)
                    .child(shown),
            )
            .child(
                div()
                    .id(row_id("cleanup-tip", at))
                    .flex_none()
                    .tooltip(tip(it.tip_commit_id.clone()))
                    .child(
                        caption(short_hash(&it.tip_commit_id).to_string(), theme)
                            .font_family(CODE_FONT),
                    ),
            )
            .child(
                caption(with_unseen_shown(&it.last_summary), theme)
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
            .when(it.upstream_gone, |this| {
                this.child(chip("upstream gone", Tone::Warn, theme))
            })
            .into_any_element()
    }

    fn draw_branch_foot(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(plan) = &self.branches else {
            return div().into_any_element();
        };
        let picked = plan
            .candidates
            .iter()
            .filter(|it| self.picked.contains(&it.name))
            .count();
        let why = self.blocked().or(if !branches_add_up(plan) {
            Some("The counts of the plan do not add up.")
        } else {
            (picked == 0).then_some("No branch is selected.")
        });
        let unchecked = (plan.unchecked_branches > 0).then(|| {
            let why = plan
                .unchecked_reason
                .as_ref()
                .map(|why| format!(": {why}"))
                .unwrap_or_default();
            let text = format!(
                "{} not checked for squash merges{why}",
                plan.unchecked_branches
            );
            caption(with_unseen_shown(&text), theme).text_color(theme.warn)
        });
        let delete = cx.listener(|view, _, window, cx| view.clean_branches(window, cx));
        foot(
            format!(
                "{} protected \u{b7} {} unmerged",
                plan.protected_branches, plan.unmerged_branches
            ),
            theme,
        )
        .children(unchecked)
        .child(div().flex_1())
        .child(button_if(
            "cleanup-delete-branches",
            format!("Delete {picked} selected"),
            Tone::Danger,
            why,
            theme,
            delete,
        ))
        .into_any_element()
    }

    fn draw_tag_head(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let plan = self.tags.as_ref();
        let number = plan.map(|plan| {
            let text = format!(
                "{} holding work / {} tags",
                plan.retained_count, plan.total_tags
            );
            chip(text, Tone::Neutral, theme)
        });
        let scan = cx.listener(|view, _, window, cx| view.scan_tags(window, cx));
        let mut notes: Vec<AnyElement> = Vec::new();
        if matches!(self.busy, Some(Busy::Tags | Busy::TagClean)) {
            notes.push(
                loading(
                    "cleanup-tags-busy",
                    "Measuring tags against the base\u{2026}",
                    theme,
                    cx,
                )
                .into_any_element(),
            );
        }
        if let Some(plan) = plan {
            if !tags_add_up(plan) {
                let text = "Tag coverage is inconsistent; deletion is disabled.";
                notes
                    .push(notice("cleanup-tags-odd", text, Tone::Danger, theme).into_any_element());
            }
            if plan.truncated {
                let text = "The tag listing was capped, so these counts describe a sample of this repository's tags, not all of them.";
                notes.push(notice("cleanup-tags-cut", text, Tone::Warn, theme).into_any_element());
            }
            if plan.total_tags == 0 {
                notes.push(caption("This repository has no tags.", theme).into_any_element());
            }
            if plan.retained_count > 0 {
                let base = with_unseen_shown(plan.compared_to.as_deref().unwrap_or("the base"));
                let text =
                    format!("Holding work {base} does not have \u{2014} kept, not deletable.");
                notes.push(caption(text, theme).into_any_element());
            }
        }
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .pt(px(12.))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(8.))
                    .child(icon(Icon::Tag, px(14.), theme.accent))
                    .child(heading("Tag retention", 3, theme))
                    .children(number)
                    .child(div().flex_1())
                    .child(button_if("cleanup-scan-tags", "Build tag plan", Tone::Neutral, self.blocked(), theme, scan)),
            )
            .child(caption("A commit held by a tag alone is on no branch, so branch cleanup counts it nowhere.", theme))
            .children(notes)
            .into_any_element()
    }

    fn draw_retained(&self, at: usize, theme: &Theme) -> AnyElement {
        let Some(tag) = self.tags.as_ref().and_then(|plan| plan.retained.get(at)) else {
            return div().into_any_element();
        };
        let ahead = count(tag.commits_ahead_of_base, "commit");
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(theme.row_height())
            .child(icon(Icon::Tag, px(13.), theme.warn))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_family(CODE_FONT)
                    .child(with_unseen_shown(&tag.name)),
            )
            .child(chip(format!("{ahead} only here"), Tone::Warn, theme))
            .into_any_element()
    }

    fn draw_tags_free(&self, theme: &Theme) -> AnyElement {
        let Some(plan) = &self.tags else {
            return div().into_any_element();
        };
        let base = with_unseen_shown(plan.compared_to.as_deref().unwrap_or("the base"));
        let text = if plan.deletable_count > 0 {
            format!("Every commit already in {base} \u{2014} safe to delete.")
        } else {
            format!("No tags are redundant with {base}.")
        };
        caption(text, theme).into_any_element()
    }

    fn draw_tag(&self, at: usize, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(tag) = self.tags.as_ref().and_then(|plan| plan.candidates.get(at)) else {
            return div().into_any_element();
        };
        let name = tag.name.clone();
        let shown = with_unseen_shown(&name);
        let on = self.picked_tags.contains(&name);
        div()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(theme.row_height())
            .child(
                pick(row_id("cleanup-tag", at), &shown, on, theme).on_click(cx.listener(
                    move |view, _, _, cx| {
                        toggle(&mut view.picked_tags, &name);
                        cx.notify();
                    },
                )),
            )
            .child(
                div()
                    .flex_none()
                    .max_w(px(360.))
                    .truncate()
                    .font_family(CODE_FONT)
                    .child(shown),
            )
            .child(
                caption(with_unseen_shown(&tag.summary), theme)
                    .flex_1()
                    .min_w_0()
                    .truncate(),
            )
            .into_any_element()
    }

    fn draw_tag_foot(&self, theme: &Theme, cx: &mut Context<Self>) -> AnyElement {
        let Some(plan) = &self.tags else {
            return div().into_any_element();
        };
        let picked = plan
            .candidates
            .iter()
            .filter(|tag| self.picked_tags.contains(&tag.name))
            .count();
        let why = self.blocked().or(if !tags_add_up(plan) {
            Some("The counts of the plan do not add up.")
        } else {
            (picked == 0).then_some("No tag is selected.")
        });
        let measured = match &plan.compared_to {
            _ if plan.uncompared_tags > 0 => {
                format!("{} couldn't be compared", plan.uncompared_tags)
            }
            Some(base) => format!("measured against {}", with_unseen_shown(base)),
            None => "no base to compare against".into(),
        };
        let cut = (plan.candidates.len() < plan.deletable_count).then(|| {
            let text = format!(
                "Showing {} of {} deletable tags.",
                plan.candidates.len(),
                plan.deletable_count
            );
            caption(text, theme).text_color(theme.warn)
        });
        let delete = cx.listener(|view, _, window, cx| view.clean_tags(window, cx));
        foot(measured, theme)
            .children(cut)
            .child(div().flex_1())
            .child(button_if(
                "cleanup-delete-tags",
                format!("Delete {picked} selected"),
                Tone::Danger,
                why,
                theme,
                delete,
            ))
            .into_any_element()
    }
}

fn foot(text: String, theme: &Theme) -> gpui::Div {
    div()
        .flex()
        .flex_wrap()
        .items_center()
        .gap(px(10.))
        .pt(px(6.))
        .border_t_1()
        .border_color(theme.border)
        .child(caption(text, theme))
}

/// A box whose name is read out and not drawn: the row beside it shows it.
fn pick(id: gpui::SharedString, name: &str, on: bool, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    checkbox(id, format!("Select {name}"), Some(on), theme)
        .flex_none()
        .size(px(20.))
        .overflow_hidden()
}

impl Render for CleanupView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::of(window, cx);
        self.blocks = self.lay_out();
        let blocks = self.blocks.len();
        surface("cleanup", "Branch and tag cleanup", &theme)
            .track_focus(&self.focus)
            .child(
                toolbar(&theme)
                    .child(icon(Icon::Trash2, px(16.), theme.accent))
                    .child(heading("Branch and tag cleanup", 2, &theme)),
            )
            .child(div().h(px(8.)).flex_none())
            .child(self.page.draw(blocks, cx, Self::draw_block))
            .children(self.asking.dialog())
    }
}

#[cfg(test)]
impl CleanupView {
    pub(super) fn show_end(&self) {
        self.page.show(self.blocks.len().saturating_sub(1));
    }
}
