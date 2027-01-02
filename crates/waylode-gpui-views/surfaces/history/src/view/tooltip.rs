// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! The card beside a commit or branch line: what the graph can only hint at.

use gpui::{anchored, deferred, div, prelude::*, px, AnyElement, Role, Window};
use waylode_gpui_views::kit::theme::{CODE_FONT, TEXT_BODY, TEXT_META, TEXT_MICRO, UI_FONT};
use waylode_gpui_views::kit::widgets::{chip, Tone};
use waylode_gpui_views::kit::{format, icon, Icon, Theme};

use super::canvas::branch;
use super::graph::{ahead, disc, label_parts};
use super::HistoryView;
use crate::model::announce::{kind, missing_parents};
use crate::model::draw::HitKind;
use crate::model::{decorations, pull, short};

const REFS: usize = 4;

impl HistoryView {
    pub(super) fn render_card(&self, theme: &Theme, window: &Window) -> Option<AnyElement> {
        let card = self.graph.card?;
        let page = self.page()?;
        let row = page.rows.get(card.hit.row)?;
        let refs = page.refs.get(&row.id).map_or(&[][..], Vec::as_slice);
        let joins = card
            .hit
            .joins
            .or_else(|| page.joins.get(&row.id).copied())
            .and_then(|at| page.rows.get(at));
        let missing = missing_parents(row);
        let authored =
            decorations::author_count(&page.authors, &row.author_name, &row.author_email);
        let request = pull::find(self.pulls.as_ref(), &row.id, &row.summary);
        let name = if row.author_name.is_empty() {
            "Unknown"
        } else {
            &row.author_name
        };
        let line = |shape: Icon, text: String| {
            div()
                .flex()
                .items_center()
                .gap(px(5.))
                .text_size(TEXT_META)
                .text_color(theme.muted)
                .child(icon(shape, px(11.), theme.muted))
                .child(div().min_w_0().child(text))
        };
        let fact = |name: &'static str, text: String| {
            div()
                .flex()
                .gap(px(8.))
                .text_size(TEXT_META)
                .child(
                    div()
                        .flex_none()
                        .w(px(52.))
                        .text_color(theme.muted)
                        .child(name),
                )
                .child(div().min_w_0().child(text))
        };
        let merges = joins.map(|target| {
            let summary = if target.summary.is_empty() {
                "No commit message"
            } else {
                &target.summary
            };
            format!("Merges into {} · {summary}", short(&target.id, 7))
        });
        let merges = merges.or_else(|| {
            (card.hit.kind == HitKind::Connector)
                .then(|| "Merges into another branch below".to_string())
        });
        let outside = missing.first().map(|first| {
            let rest = match missing.len() {
                1 => "is".into(),
                many => format!("and {} more are", many - 1),
            };
            let more = if page.has_more {
                " · load older history to follow it"
            } else {
                ""
            };
            format!(
                "Parent {} {rest} outside the loaded history{more}",
                short(first, 7)
            )
        });
        let created = {
            let ago = format::relative_time(row.timestamp, format::now_seconds());
            let exact = format::date_time(row.timestamp);
            if ago.is_empty() {
                exact
            } else {
                format!("{ago} · {exact}")
            }
        };
        let lane_ink = branch(row.color_index, theme);
        let drawn =
            div()
                .id("commit-card")
                .debug_selector(|| "commit-card".into())
                .role(Role::Tooltip)
                .flex()
                .flex_col()
                .gap(px(5.))
                .w(px(340.).min(window.viewport_size().width - px(16.)))
                .p(px(10.))
                .rounded(px(10.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.surface)
                .text_color(theme.text)
                .text_size(TEXT_BODY)
                .font_family(UI_FONT)
                .shadow_lg()
                .child(div().font_weight(gpui::FontWeight::SEMIBOLD).child(
                    if row.summary.is_empty() {
                        "No commit message".to_string()
                    } else {
                        row.summary.clone()
                    },
                ))
                .child(
                    div()
                        .font_family(CODE_FONT)
                        .text_size(TEXT_MICRO)
                        .text_color(theme.muted)
                        .child(row.id.clone()),
                )
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(px(4.))
                        .child(chip(kind(row), Tone::Neutral, theme))
                        .when(card.hit.kind == HitKind::Lane, |this| {
                            this.child(chip("Branch line", Tone::Neutral, theme))
                        })
                        .when(row.is_mainline, |this| {
                            let main = page.mainline.as_deref().unwrap_or("mainline");
                            this.child(
                                chip(format!("{main} · first-parent line"), Tone::Neutral, theme)
                                    .text_color(lane_ink)
                                    .bg(theme.tint(lane_ink)),
                            )
                        }),
                )
                .children(merges.map(|text| line(Icon::GitMerge, text)))
                .children(outside.map(|text| line(Icon::GitCommit, text)))
                .children(authored.filter(|count| *count > 0).map(|count| {
                    let commits = if count == 1 { "commit" } else { "commits" };
                    div()
                        .flex()
                        .items_center()
                        .gap(px(5.))
                        .text_size(TEXT_META)
                        .text_color(theme.muted)
                        .child(disc(
                            "commit-card-author".into(),
                            &row.author_name,
                            &row.author_email,
                        ))
                        .child(format!("{count} {commits} by {name} in the loaded history"))
                }))
                .when(!refs.is_empty(), |this| {
                    let hidden = refs.len().saturating_sub(REFS);
                    this.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(4.))
                            .children(refs.iter().take(REFS).map(|item| {
                                let (shape, ..) = label_parts(item);
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(3.))
                                    .px(px(5.))
                                    .rounded_full()
                                    .bg(theme.hover)
                                    .text_size(TEXT_MICRO)
                                    .child(icon(shape, px(9.), theme.muted))
                                    .child(item.name.clone())
                                    .children(ahead(item))
                            }))
                            .when(hidden > 0, |this| {
                                this.child(chip(format!("+{hidden} more"), Tone::Neutral, theme))
                            }),
                    )
                })
                .children(request.map(|found| line(Icon::GitPullRequest, found.line())))
                .child(fact(
                    "Author",
                    if row.author_email.is_empty() {
                        name.to_string()
                    } else {
                        format!("{name} · {}", row.author_email)
                    },
                ))
                .child(fact("Created", created))
                .child(fact(
                    "Parents",
                    format::plural(row.parent_ids.len(), "parent", "parents"),
                ));
        Some(
            deferred(
                anchored()
                    .position(card.at + gpui::point(px(12.), px(12.)))
                    .snap_to_window_with_margin(px(8.))
                    .child(drawn),
            )
            .into_any_element(),
        )
    }
}
