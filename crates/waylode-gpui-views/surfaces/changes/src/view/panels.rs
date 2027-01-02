// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! What stands around the rows: notices, how far a change reaches, the place
//! in the diff, and the bars for selected lines and for bringing back.

use gpui::{div, prelude::*, px, Context, Div, FontWeight, Role, SharedString, Stateful};
use waylode_gpui_views::kit::format::{grouped, plural};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_META, TEXT_MICRO};
use waylode_gpui_views::kit::widgets::{
    button, caption, chip, disabled_button, disclosure, dot, failure, icon_button, notice, tip,
    Tone,
};
use waylode_gpui_views::kit::{Destination, Icon, SurfaceEvent, Theme};

use super::ChangesView;
use crate::model::blast::{glance, Blast, Confidence};
use crate::model::document::churn_summary;
use crate::model::selection::Selection;
use crate::model::symbols::node_label;

impl ChangesView {
    /// Why the files of this change are not listed.
    pub(super) fn files_error(&self) -> Option<(&'static str, &str)> {
        match &self.selection {
            Selection::Nothing | Selection::File { .. } => self
                .statuses
                .error()
                .map(|why| ("Couldn't read what changed in this repository", why)),
            other => {
                let what = match other {
                    Selection::Commit { .. } => "Couldn't list the files of this commit",
                    Selection::Compare { .. } => "Couldn't list the files of the compared commits",
                    Selection::Range { .. } => "Couldn't list the files of this range",
                    _ => "Couldn't list the files of this stash",
                };
                self.files.error().map(|why| (what, why))
            }
        }
    }

    pub(super) fn render_notices(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let doc = self.document().filter(|_| !self.shows_image());
        let cut = doc.and_then(|doc| doc.cut_notice());
        let files = self.files_error();
        let note = self.files.value().and_then(|files| files.note.clone());
        let raw = self.lfs.raw && doc.is_some_and(|doc| doc.pointers.is_some());
        if cut.is_none() && files.is_none() && note.is_none() && !raw {
            return None;
        }
        Some(
            div()
                .flex()
                .flex_none()
                .flex_col()
                .gap(px(6.))
                .px(px(12.))
                .pt(px(6.))
                .children(cut.map(|text| notice("diff-cut", text, Tone::Warn, theme)))
                .children(files.map(|(what, why)| {
                    let retry = button("files-retry", "Try again", Tone::Neutral, theme).on_click(
                        cx.listener(|this, _, _, cx| {
                            this.read_statuses(cx);
                            this.read_files(cx);
                        }),
                    );
                    failure("files-failed", what, why, retry, theme)
                }))
                .children(note.map(|text| notice("files-note", text, Tone::Warn, theme)))
                .children(raw.then(|| {
                    notice(
                        "lfs-raw-note",
                        "Showing raw Git LFS v1 pointer diff",
                        Tone::Info,
                        theme,
                    )
                    .child(
                        button("lfs-back", "Back to LFS preview", Tone::Neutral, theme)
                            .on_click(cx.listener(|this, _, _, cx| this.show_pointers(false, cx))),
                    )
                })),
        )
    }

    /// How far the whole change reaches, in one line that opens.
    pub(super) fn render_blast(
        &self,
        theme: &Theme,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        if self.blast.paths.is_empty() {
            return None;
        }
        let base = div()
            .id("blast")
            .debug_selector(|| "blast".into())
            .flex()
            .flex_none()
            .flex_col()
            .mx(px(12.))
            .mt(px(6.))
            .rounded(px(8.))
            .border_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .text_size(TEXT_META);
        if let Some(why) = self.blast.radius.error() {
            let text = format!("layered impact request failed: {why}");
            return Some(base.p(px(6.)).text_color(theme.muted).child(text));
        }
        let Some(blast) = self.blast.radius.value() else {
            return Some(
                base.p(px(6.))
                    .role(Role::Status)
                    .text_color(theme.muted)
                    .child("Measuring what this change reaches…"),
            );
        };
        let view = glance(blast);
        let (ink, tone) = match view.confidence {
            Confidence::Exact => (theme.ok, Tone::Neutral),
            Confidence::Partial | Confidence::Unavailable => (theme.warn, Tone::Warn),
            _ => (theme.accent, Tone::Neutral),
        };
        let open = self.blast.open;
        let qualified = view.confidence != Confidence::Exact;
        let confidence = view.confidence.label();
        let head = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .px(px(8.))
            .child(dot(ink))
            .child(
                disclosure("blast-head", view.headline.clone(), open, theme)
                    .flex_1()
                    .min_w_0()
                    .aria_label(format!("{}, {confidence}", view.headline))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.blast.open = !this.blast.open;
                        cx.notify();
                    })),
            )
            .children(qualified.then(|| chip(confidence, tone, theme)));
        Some(
            base.child(head)
                .children(open.then(|| self.render_hops(blast, &view.caveats, theme))),
        )
    }

    fn render_hops(&self, blast: &Blast, caveats: &[String], theme: &Theme) -> Stateful<Div> {
        let files = self.blast.paths.len();
        let title = if files == 1 {
            "Blast radius · 1 changed file".to_string()
        } else {
            format!("Blast radius · all {} changed files", grouped(files as u64))
        };
        let hops = blast.layers.iter().map(|layer| {
            let nodes = layer.nodes.iter().take(3).map(|node| {
                let (symbol, file) = node_label(node);
                div()
                    .flex()
                    .gap(px(4.))
                    .child(div().font_family(CODE_FONT).child(symbol.to_string()))
                    .children(
                        file.map(|file| div().text_color(theme.muted).child(file.to_string())),
                    )
            });
            let more = layer.nodes.len().saturating_sub(3);
            div()
                .flex()
                .flex_wrap()
                .gap(px(8.))
                .text_size(TEXT_MICRO)
                .child(caption(format!("hop {}", layer.depth), theme).w(px(40.)))
                .child(caption(grouped(layer.node_count.into()), theme).w(px(50.)))
                .children(nodes)
                .children((more > 0).then(|| caption(format!("+{more} more shown"), theme)))
                .children((layer.nodes_omitted > 0).then(|| {
                    caption(
                        format!("{} not sampled", grouped(layer.nodes_omitted.into())),
                        theme,
                    )
                }))
        });
        let unmatched = (!blast.unmatched.is_empty()).then(|| {
            let names: Vec<&str> = blast.unmatched.iter().take(4).map(String::as_str).collect();
            let rest = if blast.unmatched.len() > 4 { "…" } else { "" };
            format!("Not in the index: {}{rest}", names.join(", "))
        });
        let cancelled = (blast.cancelled > 0).then(|| {
            format!(
                "{} canceled before the walk finished — the hops above are a partial answer, not an unindexed map.",
                plural(blast.cancelled, "file", "files")
            )
        });
        let refused = blast.unavailable - blast.cancelled;
        let refused = (refused > 0).then(|| {
            format!(
                "{} refused layered impact",
                plural(refused, "file", "files")
            )
        });
        let reported: Vec<&String> = blast.incomplete.iter().chain(&blast.reasons).collect();
        let reported = (!reported.is_empty()).then(|| {
            let all: Vec<&str> = reported.iter().map(|why| why.as_str()).collect();
            format!("What the engine reported: {}", all.join(" · "))
        });
        let notes = caveats.iter().map(|caveat| format!("· {caveat}")).chain(
            [unmatched, cancelled, refused, reported]
                .into_iter()
                .flatten(),
        );
        div()
            .id("blast-body")
            .debug_selector(|| "blast-body".into())
            .max_h(px(220.))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(8.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .child(div().font_weight(FontWeight::MEDIUM).child(title))
                    .children(
                        blast
                            .available
                            .then(|| caption(format!("{} impacted", grouped(blast.total)), theme)),
                    ),
            )
            .children(hops)
            .children(
                (blast.available && blast.layers.is_empty())
                    .then(|| caption("No inbound layers for these seeds.", theme)),
            )
            .children(notes.map(|note| caption(note, theme)))
    }

    /// Where the rows on screen belong, once the head of the file is gone.
    pub(super) fn render_place(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let doc = self.document()?;
        if doc.is_empty() || self.shows_image() || self.shows_lfs_card() {
            return None;
        }
        let section = doc.section_at(self.current_line())?;
        let hunk = self
            .current_hunk()
            .and_then(|at| section.hunks.iter().find(|hunk| hunk.index == at));
        if doc.outline.files.len() < 2 && hunk.is_none() {
            return None;
        }
        let symbol = self.current_symbol();
        let mono = |text: String| {
            div()
                .min_w_0()
                .truncate()
                .font_family(CODE_FONT)
                .text_color(theme.muted)
                .child(text)
        };
        let named = symbol.map(|(name, counts)| {
            let hint = format!("DevMap callers / callees for {name}");
            let suspects = format!("Find suspects for {name}: which commit since the last known good could have broken it");
            div()
                .flex()
                .min_w_0()
                .items_center()
                .gap(px(6.))
                .child(mono(name.clone()).text_color(theme.accent))
                .children(counts.as_ref().map(|counts| {
                    let more = if counts.incomplete { "+" } else { "" };
                    let text = format!("↓{} ↑{}{more}", counts.callers, counts.callees);
                    div()
                        .id("symbol-counts")
                        .debug_selector(|| "symbol-counts".into())
                        .tooltip(tip(hint))
                        .child(chip(text, Tone::Neutral, theme))
                }))
                .child(
                    button("symbol-suspects", "suspects", Tone::Neutral, theme)
                        .h(px(17.))
                        .text_size(TEXT_MICRO)
                        .aria_label(format!("Find suspects for {name}"))
                        .tooltip(tip(suspects))
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(SurfaceEvent::Go(Destination::View {
                                view: "history",
                                section: Some("suspects"),
                            }));
                        })),
                )
        });
        let heading = hunk
            .filter(|hunk| symbol.is_none() && !hunk.heading.is_empty())
            .map(|hunk| mono(hunk.heading.clone()));
        let churn = churn_summary(section.additions as usize, section.deletions as usize);
        Some(
            div()
                .debug_selector(|| "diff-place".into())
                .flex()
                .flex_none()
                .items_center()
                .gap(px(8.))
                .px(px(12.))
                .py(px(2.))
                .text_size(TEXT_MICRO)
                .children((!section.path.is_empty()).then(|| {
                    div()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::MEDIUM)
                        .child(section.path.clone())
                }))
                .children(hunk.map(|hunk| mono(hunk.header.clone()).flex_none()))
                .children(named)
                .children(heading)
                .child(div().flex_1())
                .child(caption(churn, theme)),
        )
    }

    /// What can be done with the selected lines.
    pub(super) fn render_selected(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let count = self.selected.len();
        if count == 0 {
            return None;
        }
        let staged = self.selection.is_staged();
        let blocked = self.staging_blocked();
        let label = format!(
            "{} selected ({count})",
            if staged { "Unstage" } else { "Stage" }
        );
        let stage = match blocked {
            Some(why) => disabled_button("lines-stage", label, why, theme),
            None => button("lines-stage", label, Tone::Primary, theme)
                .on_click(cx.listener(|this, _, _, cx| this.stage_selected(cx))),
        };
        let worktree = self.document().and_then(|doc| doc.worktree_id());
        let can_discard = !staged && blocked.is_none() && worktree.is_some();
        let bar = div()
            .id("lines-bar")
            .debug_selector(|| "lines-bar".into())
            .role(Role::Toolbar)
            .aria_label("Selected lines")
            .flex()
            .flex_wrap()
            .items_center()
            .gap(px(6.))
            .px(px(12.))
            .py(px(6.))
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .child(
                div()
                    .flex_1()
                    .child(format!("{} selected", plural(count, "line", "lines"))),
            )
            .child(
                button("lines-clear", "Clear", Tone::Neutral, theme).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.selected.clear();
                        cx.notify();
                    },
                )),
            )
            .child(
                button("lines-comment", "Comment", Tone::Neutral, theme)
                    .tooltip(tip("Add an anchored review comment for the selected lines"))
                    .on_click(
                        cx.listener(|this, _, window, cx| this.comment_on_selected(window, cx)),
                    ),
            )
            .child(
                button("lines-copy", "Copy", Tone::Neutral, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.copy_lines(cx))),
            )
            .when(can_discard, |this| {
                this.child(
                    button(
                        "lines-discard",
                        format!("Discard selected ({count})"),
                        Tone::Danger,
                        theme,
                    )
                    .tooltip(tip(
                        "Take the selected changes out of the file; you can undo it",
                    ))
                    .on_click(cx.listener(|this, _, _, cx| this.discard_selected(cx))),
                )
            })
            .child(stage);
        Some(div().flex_none().child(bar))
    }

    pub(super) fn render_undo(&self, theme: &Theme, cx: &mut Context<Self>) -> Option<Div> {
        let undo = self.undo.as_ref()?;
        let elsewhere = undo.repo != self.repo;
        let text = if elsewhere {
            format!("{} (in {})", undo.text, undo.repo)
        } else {
            undo.text.clone()
        };
        let bar = notice("undo-bar", SharedString::from(text), Tone::Info, theme)
            .child(
                button("undo", "Undo", Tone::Primary, theme)
                    .on_click(cx.listener(|this, _, _, cx| this.undo_discard(cx))),
            )
            .child(
                icon_button("undo-close", Icon::X, "Close", theme).on_click(cx.listener(
                    |this, _, _, cx| {
                        this.undo = None;
                        cx.notify();
                    },
                )),
            );
        Some(div().flex_none().p(px(8.)).child(bar))
    }
}
